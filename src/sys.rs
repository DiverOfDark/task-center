//! Reads the computer's state in background threads: the sampler (/proc and /sys)
//! once per tick, and one reader each for what can be slow: the graphics cards
//! (NVIDIA's library), the services (systemd over D-Bus), the containers (Docker's
//! socket, Podman's files) and the free disk space. No program is started to
//! read any of it. Everything is plain data.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::util::{RunError, read, read_i64, read_u64, run_timeout, which};

// ------------------------------------------------------------------ static
#[derive(Clone, Debug, Default)]
pub struct CpuInfo {
    pub model: String,
    pub sockets: u32,
    pub cores: u32,
    pub threads: usize,
    pub virtualization: String,
    pub caches: Vec<(String, String)>,
    pub max_mhz: Option<f64>,
    pub governor: String,
    pub driver: String,
    pub epp: String,
}

#[derive(Clone, Debug)]
pub struct DiskInfo {
    pub name: String,
    pub model: String,
    pub size: u64,
    pub kind: String,
    pub removable: bool,
}

#[derive(Clone, Debug)]
pub struct NicInfo {
    pub name: String,
    pub kind: String,
    pub mac: String,
}

#[derive(Clone, Debug)]
pub struct GpuInfo {
    pub id: String,
    pub vendor: String,
    pub slot: String,
    pub name: String,
    pub driver: String,
}

#[derive(Clone, Debug, Default)]
pub struct StaticInfo {
    pub cpu: CpuInfo,
    pub disks: Vec<DiskInfo>,
    pub nics: Vec<NicInfo>,
    pub gpus: Vec<GpuInfo>,
    /// installed memory modules, from their SPD
    pub modules: Vec<crate::dimm::Module>,
}

fn cpu_info() -> CpuInfo {
    // lscpu below knows better; this covers systems without it
    let model = fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("model name").and_then(|r| r.split_once(':')).map(|(_, v)| v.trim().to_string())))
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "Processor".into());
    let mut c = CpuInfo {
        model,
        sockets: 1,
        threads: num_cpus(),
        governor: read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor").unwrap_or("–".into()),
        driver: read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_driver").unwrap_or("–".into()),
        epp: read("/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference")
            .unwrap_or("–".into()),
        virtualization: "–".into(),
        ..Default::default()
    };
    if let Some(max) = read_u64("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq") {
        c.max_mhz = Some(max as f64 / 1000.0);
    }
    if let Ok(out) = run_timeout(Command::new("lscpu").arg("-J").env("LC_ALL", "C"), SLOW) {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
            for row in v["lscpu"].as_array().cloned().unwrap_or_default() {
                let field = row["field"].as_str().unwrap_or("").trim_end_matches(':').to_string();
                let data = row["data"].as_str().unwrap_or("").to_string();
                match field.as_str() {
                    "Model name" => c.model = data,
                    "Socket(s)" => c.sockets = data.parse().unwrap_or(1),
                    "Core(s) per socket" => c.cores = data.parse().unwrap_or(0),
                    "Virtualization" => c.virtualization = data,
                    "L1d cache" | "L1i cache" | "L2 cache" | "L3 cache" => {
                        let name = field.replace(" cache", "");
                        let val = data.split(" (").next().unwrap_or("").to_string();
                        c.caches.push((name, val));
                    }
                    _ => {}
                }
            }
        }
    }
    c.cores *= c.sockets.max(1);
    c
}

pub fn num_cpus() -> usize {
    fs::read_to_string("/proc/stat")
        .map(|s| s.lines().filter(|l| l.starts_with("cpu") && !l.starts_with("cpu ")).count())
        .unwrap_or(1)
        .max(1)
}

fn list_disks() -> Vec<DiskInfo> {
    let mut names: Vec<String> = fs::read_dir("/sys/block")
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    names.sort();
    let skip = ["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"];
    let mut out = vec![];
    for name in names {
        if skip.iter().any(|s| name.starts_with(s)) {
            continue;
        }
        let base = format!("/sys/block/{name}");
        let size = read_u64(&format!("{base}/size")).unwrap_or(0) * 512;
        if size == 0 {
            continue;
        }
        let rot = read_u64(&format!("{base}/queue/rotational")).unwrap_or(0) == 1;
        let kind = if name.starts_with("nvme") {
            "NVMe"
        } else if name.starts_with("mmcblk") {
            "SD/eMMC"
        } else if rot {
            "HDD"
        } else {
            "SSD"
        };
        let model = read(&format!("{base}/device/model"))
            .or_else(|| read(&format!("{base}/device/name")))
            .unwrap_or_else(|| name.clone());
        out.push(DiskInfo {
            removable: read_u64(&format!("{base}/removable")) == Some(1),
            name,
            model,
            size,
            kind: kind.into(),
        });
    }
    out
}

fn list_nics() -> Vec<NicInfo> {
    let mut names: Vec<String> = fs::read_dir("/sys/class/net")
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    names.sort();
    names
        .into_iter()
        .filter(|n| fs::metadata(format!("/sys/class/net/{n}/device")).is_ok())
        .map(|n| {
            let wifi = fs::metadata(format!("/sys/class/net/{n}/wireless")).is_ok()
                || fs::metadata(format!("/sys/class/net/{n}/phy80211")).is_ok();
            NicInfo {
                mac: read(&format!("/sys/class/net/{n}/address")).unwrap_or("–".into()),
                kind: if wifi { "Wi-Fi".into() } else { "Ethernet".into() },
                name: n,
            }
        })
        .collect()
}

fn lspci_name(slot: &str) -> Option<String> {
    let out = run_timeout(Command::new("lspci").args(["-s", slot]).env("LC_ALL", "C"), SLOW).ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let name = s.split_once(": ")?.1.to_string();
    let name = match name.rfind(" (rev ") {
        Some(i) => name[..i].to_string(),
        None => name,
    };
    // "Advanced Micro Devices, Inc. [AMD/ATI] Raphael [Radeon 610M]" -> "Radeon 610M"
    if let (Some(a), Some(b)) = (name.rfind('['), name.rfind(']')) {
        if b > a {
            return Some(name[a + 1..b].to_string());
        }
    }
    Some(name)
}

fn list_gpus() -> Vec<GpuInfo> {
    let have_nvsmi = which("nvidia-smi").is_some();
    let mut cards: Vec<String> = fs::read_dir("/sys/class/drm")
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    cards.retain(|c| c.starts_with("card") && c[4..].chars().all(|ch| ch.is_ascii_digit()));
    cards.sort_by_key(|c| c[4..].parse::<u32>().unwrap_or(0));
    let mut out = vec![];
    for card in cards {
        let dev = format!("/sys/class/drm/{card}/device");
        let Some(vendor) = read(&format!("{dev}/vendor")) else { continue };
        let slot = fs::canonicalize(&dev)
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
            .unwrap_or_default();
        let driver = fs::canonicalize(format!("{dev}/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
            .unwrap_or_default();
        let name = lspci_name(&slot);
        match vendor.as_str() {
            "0x10de" if have_nvsmi => out.push(GpuInfo {
                id: card, vendor: "NVIDIA".into(), slot, name: name.unwrap_or("NVIDIA GPU".into()), driver,
            }),
            "0x1002" | "0x8086" => out.push(GpuInfo {
                id: card,
                vendor: if vendor == "0x1002" { "AMD".into() } else { "Intel".into() },
                slot,
                name: name.unwrap_or("GPU".into()),
                driver,
            }),
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------- snapshot
#[derive(Clone, Debug, Default)]
pub struct CpuSnap {
    pub total: f64,
    pub per: Vec<f64>,
    pub freq_mhz: Option<f64>,
    pub temp: Option<f64>,
    pub uptime: f64,
    pub procs: usize,
    pub threads: usize,
}

#[derive(Clone, Debug, Default)]
pub struct MemSnap {
    pub total: f64,
    pub used: f64,
    pub available: f64,
    pub cached: f64,
    pub buffers: f64,
    pub committed: f64,
    pub dirty: f64,
    pub shared: f64,
    pub swap_total: f64,
    pub swap_used: f64,
    /// compressed RAM swap devices (zram)
    pub zram: Vec<ZramSnap>,
    /// every swap area from /proc/swaps
    pub swaps: Vec<SwapArea>,
    /// zswap (compressed cache in front of swap): (RAM it uses, data it holds), when enabled
    pub zswap: Option<(f64, f64)>,
    /// (SPD device, °C) for memory modules with a sensor (DDR5 spd5118, DDR4 jc42),
    /// keyed like dimm::Module::dev ("13-0051")
    pub module_temps: Vec<(String, f64)>,
}

#[derive(Clone, Debug, Default)]
pub struct ZramSnap {
    pub name: String,
    pub algorithm: String,
    /// the device's size: how much uncompressed data it can hold
    pub disksize: f64,
    /// data stored, before compression
    pub orig: f64,
    /// that data compressed
    pub compr: f64,
    /// RAM the device really uses (compressed data plus bookkeeping)
    pub mem_used: f64,
    pub mem_limit: f64,
    pub same_pages: f64,
}

#[derive(Clone, Debug, Default)]
pub struct SwapArea {
    pub name: String,
    pub kind: String,
    pub size: f64,
    pub used: f64,
    pub priority: i64,
}

#[derive(Clone, Debug, Default)]
pub struct DiskSnap {
    pub busy: f64,
    pub read: f64,
    pub write: f64,
    pub total_read: f64,
    pub total_written: f64,
    pub resp_ms: f64,
    pub parts: Vec<PartSnap>,
    /// drive temperature in °C (NVMe always; SATA when the drivetemp kernel module is loaded)
    pub temp: Option<f64>,
    /// the hottest of the drive's other sensors, when it has more than one
    pub temp_max_sensor: Option<f64>,
}

/// One partition of a disk, with its space if it is mounted and readable.
#[derive(Clone, Debug, Default)]
pub struct PartSnap {
    pub name: String,
    pub size: f64,
    pub label: String,
    pub fstype: String,
    pub mounts: Vec<String>,
    /// (total, used, free for you) in bytes; None when not mounted or not readable
    pub space: Option<(f64, f64, f64)>,
}

#[derive(Clone, Debug, Default)]
pub struct NetSnap {
    pub rx: f64,
    pub tx: f64,
    pub total_rx: f64,
    pub total_tx: f64,
    pub ipv4: String,
    pub ipv6: String,
    pub speed: Option<i64>,
    pub state: String,
}

#[derive(Clone, Debug, Default)]
pub struct GpuSnap {
    pub util: Option<f64>,
    pub mem_used: Option<f64>,
    pub mem_total: Option<f64>,
    pub temp: Option<f64>,
    pub power: Option<f64>,
    pub power_limit: Option<f64>,
    pub clock: Option<f64>,
    pub mem_clock: Option<f64>,
    pub max_clock: Option<f64>,
    pub enc: Option<f64>,
    pub dec: Option<f64>,
    pub fan: Option<f64>,
    pub driver_version: String,
    pub link: String,
    /// graphics memory temperature (AMD dedicated cards; NVIDIA data-centre cards)
    pub mem_temp: Option<f64>,
    /// the hottest spot on the chip (AMD "junction")
    pub hotspot: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct FanSnap {
    pub id: String,
    pub label: String,
    pub chip: String,
    pub rpm: f64,
    /// how hard the fan is driven: the PWM duty cycle, 0–255 (pwmN next to fanN)
    pub pwm: Option<u8>,
    /// who sets it (pwmN_enable): 0 full speed, 1 manual, 2 and up the chip's automatic modes
    pub pwm_mode: Option<u8>,
}

impl FanSnap {
    /// the duty cycle in %
    pub fn duty(&self) -> Option<f64> {
        self.pwm.map(|p| p as f64 / 255.0 * 100.0)
    }
}

#[derive(Clone, Debug)]
pub struct BatterySnap {
    pub percent: f64,
    pub status: String,
}

#[derive(Clone, Debug, Default)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub name: String,
    pub user: String,
    pub state: char,
    pub threads: u64,
    pub cpu: f64,
    pub mem: f64,
    pub disk: f64,
    pub gpu: f64,
    pub gpu_mem: f64,
    /// (usage %, memory bytes) for each GPU, in the order of StaticInfo::gpus
    pub per_gpu: Vec<(f64, f64)>,
    pub cgroup: Arc<str>,
    pub app_unit: Option<Arc<str>>,
    pub service: Option<Arc<str>>,
    pub user_scope: bool,
    /// (engine, container id) when the process runs in a Docker or Podman container
    pub container: Option<(&'static str, Arc<str>)>,
    /// the AppImage's mount folder (/tmp/.mount_XXXX) when the process comes from an AppImage
    pub appimage: Option<Arc<str>>,
    pub cmd: Arc<str>,
    pub exe: Arc<str>,
    pub started: f64,
    /// start time in clock ticks since boot (field 22 of /proc/<pid>/stat): tells a reused pid apart
    pub start_ticks: u64,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct Unit {
    pub unit: String,
    #[serde(default)]
    pub active: String,
    #[serde(default)]
    pub sub: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub seq: u64,
    pub cpu: CpuSnap,
    pub mem: MemSnap,
    pub disks: HashMap<String, DiskSnap>,
    pub nets: HashMap<String, NetSnap>,
    pub gpus: HashMap<String, GpuSnap>,
    pub fans: Vec<FanSnap>,
    pub battery: Option<BatterySnap>,
    pub procs: Vec<Proc>,
    pub services_system: Arc<Vec<Unit>>,
    pub services_user: Arc<Vec<Unit>>,
    /// the devices as of this sample; a new Arc when a disk or network card came or went
    pub info: Arc<StaticInfo>,
    /// running Docker and Podman containers (names for the ids found in cgroups)
    pub containers: Arc<Vec<Container>>,
    /// SMART health of each disk, by kernel name; refreshed about once a minute
    pub health: Arc<crate::health::Report>,
}

#[derive(Clone, Debug, Default)]
pub struct Container {
    pub engine: &'static str,
    pub id: String,
    pub name: String,
    pub image: String,
}

// ----------------------------------------------------------------- readers
/// The readers. Each runs on its own thread, so a slow one (a hung nvidia-smi,
/// a disk that doesn't answer) only holds back its own numbers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Sampler,
    Gpu,
    Services,
    Containers,
    Space,
}

impl Source {
    const ALL: [Source; 5] = [Source::Sampler, Source::Gpu, Source::Services, Source::Containers, Source::Space];

    pub fn label(self) -> &'static str {
        match self {
            Source::Sampler => "Usage",
            Source::Gpu => "Graphics card",
            Source::Services => "Service",
            Source::Containers => "Container",
            Source::Space => "Disk space",
        }
    }
}

/// How long an outside command or a question to a daemon may take.
const SLOW: Duration = Duration::from_secs(5);

/// What the GPU reader found: each card's numbers and, for NVIDIA, each process's share.
#[derive(Default)]
struct GpuData {
    snaps: HashMap<String, GpuSnap>,
    procs: HashMap<i32, Vec<(f64, f64)>>,
}

pub struct Shared {
    pub latest: Mutex<Option<Arc<Snapshot>>>,
    pub interval_ms: AtomicU64,
    /// take a sample now instead of waiting for the next one
    pub poke: AtomicBool,
    pub stop: AtomicBool,
    pub health: Mutex<Arc<crate::health::Report>>,
    /// how often a reader crashed and was started again
    pub restarts: AtomicU64,
    refresh_services: AtomicBool,
    /// a fingerprint of the containers that have processes (0: none), to look up
    /// their names when it changes
    containers_key: AtomicU64,
    gpu: Mutex<Arc<GpuData>>,
    services: Mutex<(Arc<Vec<Unit>>, Arc<Vec<Unit>>)>,
    containers: Mutex<Arc<Vec<Container>>>,
    /// disk -> its partitions and their free space
    parts: Mutex<Arc<HashMap<String, Vec<PartSnap>>>>,
    /// what the sampler is reading right now, to name it when it gets stuck
    stage: Mutex<&'static str>,
    epoch: Instant,
    /// per Source: when it last delivered (ms since `epoch`) and how often it is expected to (0: not running)
    beats: [AtomicU64; 5],
    periods: [AtomicU64; 5],
}

/// Locks even after a reader crashed while holding the lock: the data is plain values, never half-written.
pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn new(interval_ms: u64, has_gpu: bool) -> Self {
        Shared {
            latest: Mutex::new(None),
            interval_ms: AtomicU64::new(interval_ms),
            poke: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            health: Mutex::new(Arc::new(crate::health::Report::default())),
            restarts: AtomicU64::new(0),
            refresh_services: AtomicBool::new(false),
            containers_key: AtomicU64::new(0),
            gpu: Default::default(),
            services: Default::default(),
            containers: Default::default(),
            parts: Default::default(),
            stage: Mutex::new(""),
            epoch: Instant::now(),
            beats: Default::default(),
            periods: [interval_ms, if has_gpu { interval_ms } else { 0 }, 3000, 5000, 3000].map(AtomicU64::new),
        }
    }

    /// After an action: sample again right away, with a fresh list of services.
    pub fn wake(&self) {
        self.refresh_services.store(true, Ordering::Relaxed);
        self.poke.store(true, Ordering::Relaxed);
    }

    fn beat(&self, src: Source) {
        self.beats[src as usize].store(self.epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    /// The readers that are overdue, and how old their numbers are.
    pub fn stale(&self) -> Vec<(Source, Duration)> {
        let now = self.epoch.elapsed().as_millis() as u64;
        Source::ALL
            .iter()
            .filter_map(|&src| {
                let period = self.periods[src as usize].load(Ordering::Relaxed);
                let age = now.saturating_sub(self.beats[src as usize].load(Ordering::Relaxed));
                (period > 0 && age > period * 4 + 2000).then(|| (src, Duration::from_millis(age)))
            })
            .collect()
    }

    /// What the sampler is reading at the moment ("" between samples).
    pub fn stage(&self) -> &'static str {
        *lock(&self.stage)
    }
}

/// Sleeps in small steps, so a stop or a wake-up takes effect quickly.
fn nap(sh: &Shared, dur: Duration, wake: Option<&AtomicBool>) {
    let t0 = Instant::now();
    while t0.elapsed() < dur && !sh.stop.load(Ordering::Relaxed) && !wake.is_some_and(|w| w.load(Ordering::Relaxed)) {
        std::thread::sleep(Duration::from_millis(50).min(dur.saturating_sub(t0.elapsed())));
    }
}

/// Ends a reader's round: notes that it delivered, then waits for the next one.
/// A round that took long is followed by a longer wait, so a reader slowed down
/// by a busy computer never uses more than half of one processor.
fn pace(sh: &Shared, src: Source, t0: Instant, period: Duration, ok: bool, wake: Option<&AtomicBool>) {
    let took = t0.elapsed();
    let wait = period.max(took * 2);
    if ok {
        sh.periods[src as usize].store(wait.as_millis() as u64, Ordering::Relaxed);
        sh.beat(src);
    }
    nap(sh, wait.saturating_sub(took), wake);
}

/// Runs a reader on its own thread and starts it again (with fresh state) if it crashes.
fn spawn(name: &'static str, sh: &Arc<Shared>, body: impl Fn(&Shared) + Send + 'static) {
    let sh = sh.clone();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            while !sh.stop.load(Ordering::Relaxed) {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&sh))).is_ok() {
                    return;
                }
                // the reason was printed to stderr
                sh.restarts.fetch_add(1, Ordering::Relaxed);
                nap(&sh, Duration::from_secs(1), None);
            }
        })
        .expect("reader thread");
}

pub fn start(info: Arc<StaticInfo>, repaint: impl Fn() + Send + 'static, interval_ms: u64) -> Arc<Shared> {
    let shared = Arc::new(Shared::new(interval_ms, !info.gpus.is_empty()));
    // SMART changes slowly and UDisks only re-reads it every few minutes: once a minute
    spawn("disk-health", &shared, |sh| {
        while !sh.stop.load(Ordering::Relaxed) {
            let names: Vec<String> = list_disks().into_iter().map(|d| d.name).collect();
            let h = crate::health::read_all(&names);
            *lock(&sh.health) = Arc::new(h);
            nap(sh, Duration::from_secs(60), None);
        }
    });
    if !info.gpus.is_empty() {
        let info = info.clone();
        spawn("gpu", &shared, move |sh| {
            let mut reader = GpuReader::new(info.clone());
            let mut first = true;
            while !sh.stop.load(Ordering::Relaxed) {
                let t0 = Instant::now();
                *lock(&sh.gpu) = Arc::new(reader.read());
                if std::mem::take(&mut first) {
                    sh.poke.store(true, Ordering::Relaxed);
                }
                pace(sh, Source::Gpu, t0, Duration::from_millis(sh.interval_ms.load(Ordering::Relaxed)), true, None);
            }
        });
    }
    spawn("services", &shared, |sh| {
        let mut first = true;
        let (mut system_bus, mut user_bus) = (Systemd::new(false), Systemd::new(true));
        while !sh.stop.load(Ordering::Relaxed) {
            let t0 = Instant::now();
            let forced = sh.refresh_services.swap(false, Ordering::Relaxed);
            let (system, user) = (system_bus.list_services(), user_bus.list_services());
            let ok = system.is_some() && user.is_some();
            {
                let mut cur = lock(&sh.services);
                if let Some(u) = system {
                    cur.0 = Arc::new(u);
                }
                if let Some(u) = user {
                    cur.1 = Arc::new(u);
                }
            }
            if forced || std::mem::take(&mut first) {
                // show the new list now, not at the next sample
                sh.poke.store(true, Ordering::Relaxed);
            }
            pace(sh, Source::Services, t0, Duration::from_secs(3), ok, Some(&sh.refresh_services));
        }
    });
    spawn("containers", &shared, |sh| {
        let mut found: [Vec<Container>; 2] = Default::default();
        let (mut done, mut at) = (0, Instant::now());
        while !sh.stop.load(Ordering::Relaxed) {
            // names are looked up when a container comes or goes, and once a minute in case one was renamed
            let key = sh.containers_key.load(Ordering::Relaxed);
            if key == 0 || (key == done && at.elapsed() < Duration::from_secs(60)) {
                sh.beat(Source::Containers);
                nap(sh, Duration::from_millis(500), None);
                continue;
            }
            let mut ok = true;
            for (i, list) in [docker_containers(), podman_containers()].into_iter().enumerate() {
                match list {
                    Ok(list) => found[i] = list,
                    Err(RunError::Timeout) => ok = false, // keep the names known so far
                    Err(RunError::Spawn) => found[i].clear(),
                }
            }
            *lock(&sh.containers) = Arc::new(found.concat());
            sh.poke.store(true, Ordering::Relaxed);
            if ok {
                (done, at) = (key, Instant::now());
            } else {
                nap(sh, Duration::from_secs(5), None);
            }
        }
    });
    // free space asks the file system, which can take long on a busy or failing disk
    let first_info = info.clone();
    spawn("disk-space", &shared, move |sh| {
        let mut first = true;
        while !sh.stop.load(Ordering::Relaxed) {
            let t0 = Instant::now();
            let info = lock(&sh.latest).as_ref().map(|s| s.info.clone()).unwrap_or_else(|| first_info.clone());
            let mounts = mount_table();
            let parts: HashMap<String, Vec<PartSnap>> =
                info.disks.iter().map(|d| (d.name.clone(), partitions(&d.name, &mounts))).collect();
            *lock(&sh.parts) = Arc::new(parts);
            if std::mem::take(&mut first) {
                sh.poke.store(true, Ordering::Relaxed);
            }
            pace(sh, Source::Space, t0, Duration::from_secs(3), true, None);
        }
    });
    spawn("sampler", &shared, move |sh| {
        let mut s = Sampler::new(info.clone());
        while !sh.stop.load(Ordering::Relaxed) {
            let t0 = Instant::now();
            sh.poke.store(false, Ordering::Relaxed);
            let snap = s.sample(sh);
            *lock(&sh.latest) = Some(Arc::new(snap));
            repaint();
            pace(sh, Source::Sampler, t0, Duration::from_millis(sh.interval_ms.load(Ordering::Relaxed)), true, Some(&sh.poke));
            // a sample asked for right after another would measure usage over a few
            // milliseconds, which reads as a spike of 100%
            nap(sh, Duration::from_millis(250).saturating_sub(t0.elapsed()), None);
        }
    });
    shared
}

/// The NVIDIA cards, through the driver's own library (libnvidia-ml, which comes
/// with the driver). Asking it is a function call: no program is started.
struct Nvidia {
    lib: nvml_wrapper::Nvml,
    driver: String,
    /// (index in StaticInfo::gpus, the library's device number)
    cards: Vec<(usize, u32)>,
    /// time of the newest per-process usage sample seen on each card
    seen: Vec<u64>,
    /// GeForce cards have no memory temperature: asked once, then left alone
    mem_temp: bool,
}

impl Nvidia {
    fn open(info: &StaticInfo) -> Option<Nvidia> {
        let lib = nvml_wrapper::Nvml::init().ok()?;
        let mut cards = vec![];
        for n in 0..lib.device_count().ok()? {
            // the library writes the slot as 00000000:01:00.0, the kernel as 0000:01:00.0
            let Some(slot) = lib.device_by_index(n).and_then(|d| d.pci_info()).ok().map(|p| p.bus_id.to_lowercase()) else {
                continue;
            };
            if let Some(i) = info.gpus.iter().position(|g| g.vendor == "NVIDIA" && slot.ends_with(&g.slot.to_lowercase())) {
                cards.push((i, n));
            }
        }
        let driver = lib.sys_driver_version().unwrap_or_default();
        Some(Nvidia { seen: vec![0; cards.len()], lib, driver, cards, mem_temp: true })
    }

    /// Fills in each card's numbers and each process's (usage %, memory) per card.
    /// Returns whether any program is using a card.
    fn read(&mut self, info: &StaticInfo, snaps: &mut HashMap<String, GpuSnap>, procs: &mut HashMap<i32, Vec<(f64, f64)>>) -> bool {
        use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};
        use nvml_wrapper::enums::device::{SampleValue, UsedGpuMemory};
        let n_gpus = info.gpus.len();
        let mut busy = false;
        for (k, &(gi, n)) in self.cards.iter().enumerate() {
            let Ok(dev) = self.lib.device_by_index(n) else { continue };
            let num = |x: Result<u32, nvml_wrapper::error::NvmlError>| x.ok().map(|v| v as f64);
            let mem = dev.memory_info().ok();
            let mut mem_temp = None;
            if self.mem_temp {
                let field = nvml_wrapper::structs::device::FieldId(nvml_wrapper::sys_exports::field_id::NVML_FI_DEV_MEMORY_TEMP);
                mem_temp = match dev.field_values_for(&[field]).ok().and_then(|v| v.into_iter().next()?.ok()?.value.ok()) {
                    Some(SampleValue::U32(t)) => Some(t as f64),
                    Some(SampleValue::U64(t)) => Some(t as f64),
                    Some(SampleValue::I64(t)) => Some(t as f64),
                    Some(SampleValue::F64(t)) => Some(t),
                    None => None,
                }
                .filter(|t| *t > 0.0 && *t < 200.0);
                self.mem_temp = mem_temp.is_some();
            }
            snaps.insert(info.gpus[gi].id.clone(), GpuSnap {
                util: dev.utilization_rates().ok().map(|u| u.gpu as f64),
                mem_used: mem.as_ref().map(|m| m.used as f64),
                mem_total: mem.as_ref().map(|m| m.total as f64),
                temp: num(dev.temperature(TemperatureSensor::Gpu)),
                mem_temp,
                hotspot: None,
                // the library counts in milliwatts
                power: num(dev.power_usage()).map(|mw| mw / 1000.0),
                power_limit: num(dev.power_management_limit()).map(|mw| mw / 1000.0),
                clock: num(dev.clock_info(Clock::Graphics)),
                mem_clock: num(dev.clock_info(Clock::Memory)),
                max_clock: num(dev.max_clock_info(Clock::Graphics)),
                enc: dev.encoder_utilization().ok().map(|u| u.utilization as f64),
                dec: dev.decoder_utilization().ok().map(|u| u.utilization as f64),
                fan: num(dev.fan_speed(0)),
                driver_version: self.driver.clone(),
                link: match (dev.current_pcie_link_gen(), dev.current_pcie_link_width()) {
                    (Ok(link_gen), Ok(width)) => format!("PCIe Gen {link_gen} x{width}"),
                    _ => "–".into(),
                },
            });
            // memory: a program that both computes and draws is in both lists, with the same number
            let mut memory: HashMap<u32, u64> = HashMap::new();
            for list in [dev.running_compute_processes(), dev.running_graphics_processes()] {
                for p in list.unwrap_or_default() {
                    let used = if let UsedGpuMemory::Used(bytes) = p.used_gpu_memory { bytes } else { 0 };
                    let m = memory.entry(p.pid).or_insert(0);
                    *m = (*m).max(used);
                }
            }
            busy |= !memory.is_empty();
            for (pid, bytes) in memory {
                procs.entry(pid as i32).or_insert_with(|| vec![(0.0, 0.0); n_gpus])[gi].1 += bytes as f64;
            }
            // usage: each process's newest sample of the last two seconds (the driver takes about one a second)
            let since = self.seen[k].saturating_sub(2_000_000);
            let mut newest: HashMap<u32, (u64, u32)> = HashMap::new();
            for s in dev.process_utilization_stats(since).unwrap_or_default() {
                self.seen[k] = self.seen[k].max(s.timestamp);
                if newest.get(&s.pid).is_none_or(|x| x.0 <= s.timestamp) {
                    newest.insert(s.pid, (s.timestamp, s.sm_util));
                }
            }
            for (pid, (_, sm)) in newest {
                procs.entry(pid as i32).or_insert_with(|| vec![(0.0, 0.0); n_gpus])[gi].0 += (sm as f64).min(100.0);
            }
        }
        busy
    }
}

/// Reads the graphics cards: NVIDIA through its library, AMD and Intel from /sys.
struct GpuReader {
    info: Arc<StaticInfo>,
    nvidia: Option<Nvidia>,
    /// the library is closed until then
    closed_until: Option<Instant>,
    nv: HashMap<String, GpuSnap>,
    nv_procs: HashMap<i32, Vec<(f64, f64)>>,
}

impl GpuReader {
    fn new(info: Arc<StaticInfo>) -> Self {
        GpuReader { info, nvidia: None, closed_until: None, nv: HashMap::new(), nv_procs: HashMap::new() }
    }

    fn read(&mut self) -> GpuData {
        let info = self.info.clone();
        let nv: Vec<&GpuInfo> = info.gpus.iter().filter(|g| g.vendor == "NVIDIA").collect();
        let pm = |g: &GpuInfo, file: &str| read(&format!("/sys/bus/pci/devices/{}/power/{file}", g.slot));
        // asking a powered-down card (hybrid laptops) wakes it and keeps it awake
        let asleep = !nv.is_empty() && nv.iter().all(|g| pm(g, "runtime_status").as_deref() == Some("suspended"));
        if asleep {
            self.nvidia = None;
            self.closed_until = None;
            self.nv.clear();
            self.nv_procs.clear();
        } else if !nv.is_empty() {
            if self.nvidia.is_none() && self.closed_until.is_none_or(|t| Instant::now() >= t) {
                self.nvidia = Nvidia::open(&info);
                // no library (no driver): look again now and then, it costs next to nothing
                self.closed_until = self.nvidia.is_none().then(|| Instant::now() + Duration::from_secs(30));
            }
            if let Some(nvidia) = &mut self.nvidia {
                self.nv.clear();
                self.nv_procs.clear();
                let busy = nvidia.read(&info, &mut self.nv, &mut self.nv_procs);
                // An open library keeps the card powered. When nothing uses a card that may power
                // down, let go of it for a few seconds: its last numbers stay on screen meanwhile.
                if !busy && nv.iter().all(|g| pm(g, "control").as_deref() == Some("auto")) {
                    self.nvidia = None;
                    self.closed_until = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }
        let mut out = self.nv.clone();
        for g in info.gpus.iter().filter(|g| g.vendor != "NVIDIA") {
            let dev = format!("/sys/class/drm/{}/device", g.id);
            let hw = first_hwmon(&dev);
            let hwr = |f: &str| hw.as_ref().and_then(|h| read_i64(&format!("{h}/{f}")));
            let power = hwr("power1_average").or_else(|| hwr("power1_input"));
            out.insert(g.id.clone(), GpuSnap {
                util: read_u64(&format!("{dev}/gpu_busy_percent")).map(|x| x as f64),
                mem_used: read_u64(&format!("{dev}/mem_info_vram_used")).map(|x| x as f64),
                mem_total: read_u64(&format!("{dev}/mem_info_vram_total")).map(|x| x as f64),
                temp: hwr("temp1_input").map(|t| t as f64 / 1000.0),
                power: power.map(|p| p as f64 / 1e6),
                clock: hwr("freq1_input").map(|c| c as f64 / 1e6),
                enc: read_u64(&format!("{dev}/vcn_busy_percent")).map(|x| x as f64),
                mem_temp: hw.as_deref().and_then(|h| hwmon_temp(h, "mem")),
                hotspot: hw.as_deref().and_then(|h| hwmon_temp(h, "junction")),
                driver_version: g.driver.clone(),
                link: "–".into(),
                ..Default::default()
            });
        }
        GpuData { snaps: out, procs: self.nv_procs.clone() }
    }
}

pub fn load_static() -> StaticInfo {
    StaticInfo { cpu: cpu_info(), disks: list_disks(), nics: list_nics(), gpus: list_gpus(), modules: crate::dimm::read_modules() }
}

struct ProcPrev {
    ticks: u64,
    io: Option<u64>,
}

struct Sampler {
    info: Arc<StaticInfo>,
    seq: u64,
    prev_time: Option<Instant>,
    prev_cpu: Vec<(u64, u64)>,
    prev_disk: HashMap<String, Vec<u64>>,
    prev_net: HashMap<String, (u64, u64)>,
    prev_proc: HashMap<(i32, u64), ProcPrev>,
    cgroup_cache: HashMap<(i32, u64), (Arc<str>, Option<Arc<str>>, Option<Arc<str>>, bool)>,
    /// (command line, program, comm it was read under): read again when the process exec()s
    cmd_cache: HashMap<(i32, u64), (Arc<str>, Arc<str>, String)>,
    users: HashMap<u32, String>,
    /// the GPU reader's latest numbers
    gpu: Arc<GpuData>,
    /// (pid, drm client id) -> busy nanoseconds last tick, for AMD/Intel per-process usage
    prev_drm: HashMap<(i32, String), u64>,
    /// pid -> its /dev/dri file handles
    drm_fds: HashMap<i32, Vec<String>>,
    /// our own user: other users' graphics handles come from root, when it's turned on
    my_uid: u32,
    clk_tck: f64,
    page_size: f64,
    boot_time: f64,
    temp_path: Option<String>,
}

impl Sampler {
    fn new(info: Arc<StaticInfo>) -> Self {
        let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as f64;
        let boot_time = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("btime")).and_then(|l| l[6..].trim().parse().ok()))
            .unwrap_or(0.0);
        Sampler {
            info,
            seq: 0,
            prev_time: None,
            prev_cpu: vec![],
            prev_disk: HashMap::new(),
            prev_net: HashMap::new(),
            prev_proc: HashMap::new(),
            cgroup_cache: HashMap::new(),
            cmd_cache: HashMap::new(),
            users: load_users(),
            gpu: Default::default(),
            prev_drm: HashMap::new(),
            drm_fds: HashMap::new(),
            my_uid: unsafe { libc::getuid() },
            clk_tck: if clk_tck > 0.0 { clk_tck } else { 100.0 },
            page_size: if page_size > 0.0 { page_size } else { 4096.0 },
            boot_time,
            temp_path: find_cpu_temp(),
        }
    }

    fn sample(&mut self, sh: &Shared) -> Snapshot {
        let stage = |what: &'static str| *lock(&sh.stage) = what;
        let now = Instant::now();
        let dt = self.prev_time.map(|p| now.duration_since(p).as_secs_f64());
        self.prev_time = Some(now);
        self.seq += 1;
        // look for plugged-in or removed disks and network cards every third sample
        if self.seq % 3 == 0 {
            stage("the list of devices");
            let disks = list_disks();
            let nics = list_nics();
            let same_disks = disks.iter().map(|d| &d.name).eq(self.info.disks.iter().map(|d| &d.name));
            let same_nics = nics.iter().map(|n| &n.name).eq(self.info.nics.iter().map(|n| &n.name));
            if !same_disks || !same_nics {
                let mut info = (*self.info).clone();
                info.disks = disks;
                info.nics = nics;
                self.info = Arc::new(info);
            }
        }
        let mut snap = Snapshot { seq: self.seq, info: self.info.clone(), ..Default::default() };
        stage("the processor");
        snap.cpu = self.cpu();
        stage("the memory");
        snap.mem = mem();
        stage("the disks");
        let parts = lock(&sh.parts).clone();
        snap.disks = self.disks(dt, &parts);
        stage("the network");
        snap.nets = self.nets(dt);
        stage("the fans");
        snap.fans = fans();
        snap.battery = battery();
        // what the other readers found last
        self.gpu = lock(&sh.gpu).clone();
        snap.gpus = self.gpu.snaps.clone();
        stage("the processes");
        let (procs, threads) = self.procs(dt);
        stage("");
        snap.cpu.procs = procs.len();
        snap.cpu.threads = threads;
        snap.procs = procs;
        (snap.services_system, snap.services_user) = lock(&sh.services).clone();
        sh.containers_key.store(containers_key(&snap.procs), Ordering::Relaxed);
        snap.containers = lock(&sh.containers).clone();
        snap.health = lock(&sh.health).clone();
        snap
    }

    fn cpu(&mut self) -> CpuSnap {
        let stat = fs::read_to_string("/proc/stat").unwrap_or_default();
        let mut cur = vec![]; // (busy, total), first is the aggregate line
        for line in stat.lines().filter(|l| l.starts_with("cpu")) {
            let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            if v.len() < 4 {
                continue;
            }
            let total: u64 = v.iter().take(8).sum();
            let idle = v[3] + v.get(4).copied().unwrap_or(0);
            cur.push((total - idle, total));
        }
        let mut pcts = vec![];
        for (i, (busy, total)) in cur.iter().enumerate() {
            let p = match self.prev_cpu.get(i) {
                Some((pb, pt)) if total > pt => (busy.saturating_sub(*pb)) as f64 / (total - pt) as f64 * 100.0,
                _ => 0.0,
            };
            pcts.push(p.clamp(0.0, 100.0));
        }
        self.prev_cpu = cur;
        let total = pcts.first().copied().unwrap_or(0.0);
        let per = pcts.into_iter().skip(1).collect::<Vec<_>>();
        let mut freqs = vec![];
        for i in 0..self.info.cpu.threads {
            if let Some(f) = read_u64(&format!("/sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq")) {
                freqs.push(f as f64 / 1000.0);
            }
        }
        let freq_mhz = if freqs.is_empty() { None } else { Some(freqs.iter().sum::<f64>() / freqs.len() as f64) };
        let temp = self.temp_path.as_ref().and_then(|p| read_i64(p)).map(|t| t as f64 / 1000.0);
        let uptime = read("/proc/uptime")
            .and_then(|s| s.split_whitespace().next().and_then(|x| x.parse().ok()))
            .unwrap_or(0.0);
        CpuSnap { total, per, freq_mhz, temp, uptime, procs: 0, threads: 0 }
    }

    fn disks(&mut self, dt: Option<f64>, parts: &HashMap<String, Vec<PartSnap>>) -> HashMap<String, DiskSnap> {
        let text = fs::read_to_string("/proc/diskstats").unwrap_or_default();
        let mut out = HashMap::new();
        for line in text.lines() {
            let p: Vec<&str> = line.split_whitespace().collect();
            if p.len() < 14 || !self.info.disks.iter().any(|d| d.name == p[2]) {
                continue;
            }
            let v: Vec<u64> = p[3..14].iter().map(|x| x.parse().unwrap_or(0)).collect();
            let name = p[2].to_string();
            let mut s = DiskSnap {
                total_read: v[2] as f64 * 512.0,
                total_written: v[6] as f64 * 512.0,
                ..Default::default()
            };
            if let (Some(prev), Some(dt)) = (self.prev_disk.get(&name), dt) {
                s.busy = ((v[9].saturating_sub(prev[9])) as f64 / (dt * 1000.0) * 100.0).clamp(0.0, 100.0);
                s.read = v[2].saturating_sub(prev[2]) as f64 * 512.0 / dt;
                s.write = v[6].saturating_sub(prev[6]) as f64 * 512.0 / dt;
                let ops = v[0].saturating_sub(prev[0]) + v[4].saturating_sub(prev[4]);
                if ops > 0 {
                    s.resp_ms = (v[3].saturating_sub(prev[3]) + v[7].saturating_sub(prev[7])) as f64 / ops as f64;
                }
            }
            self.prev_disk.insert(name.clone(), v);
            s.parts = parts.get(&name).cloned().unwrap_or_default();
            (s.temp, s.temp_max_sensor) = disk_temps(&name);
            out.insert(name, s);
        }
        out
    }

    fn nets(&mut self, dt: Option<f64>) -> HashMap<String, NetSnap> {
        let text = fs::read_to_string("/proc/net/dev").unwrap_or_default();
        let addrs = interface_addresses();
        let mut out = HashMap::new();
        for line in text.lines().skip(2) {
            let Some((name, rest)) = line.split_once(':') else { continue };
            let name = name.trim().to_string();
            if !self.info.nics.iter().any(|n| n.name == name) {
                continue;
            }
            let v: Vec<u64> = rest.split_whitespace().map(|x| x.parse().unwrap_or(0)).collect();
            if v.len() < 9 {
                continue;
            }
            let (rx_b, tx_b) = (v[0], v[8]);
            let mut s = NetSnap { total_rx: rx_b as f64, total_tx: tx_b as f64, ..Default::default() };
            if let (Some((prx, ptx)), Some(dt)) = (self.prev_net.get(&name), dt) {
                s.rx = rx_b.saturating_sub(*prx) as f64 / dt;
                s.tx = tx_b.saturating_sub(*ptx) as f64 / dt;
            }
            self.prev_net.insert(name.clone(), (rx_b, tx_b));
            let (v4, v6) = addrs.get(&name).cloned().unwrap_or_default();
            s.ipv4 = v4.unwrap_or("–".into());
            s.ipv6 = v6.unwrap_or("–".into());
            s.speed = read_i64(&format!("/sys/class/net/{name}/speed")).filter(|x| *x > 0);
            s.state = read(&format!("/sys/class/net/{name}/operstate")).unwrap_or("unknown".into());
            out.insert(name, s);
        }
        out
    }

    /// AMD and Intel GPUs report each program's use in /proc/<pid>/fdinfo for its
    /// /dev/dri handles (busy time per engine and memory). Only readable for your own programs.
    /// `from_root`: the fdinfo texts root read (another user's process), else they're read here.
    fn drm_usage(&mut self, pid: i32, dt: Option<f64>, per_gpu: &mut [(f64, f64)], from_root: Option<&Vec<(String, String)>>) {
        let infos: Vec<String> = match from_root {
            Some(list) => list.iter().map(|x| x.1.clone()).collect(),
            None => {
                // finding the handles means reading every open file, so it's redone only every 5 samples
                // (a different fifth of the processes each time, to spread the work)
                let fresh = self.drm_fds.contains_key(&pid) && (self.seq + pid as u64) % 5 != 0;
                if !fresh {
                    let mut list = vec![];
                    if let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) {
                        for fd in fds.filter_map(|e| e.ok()) {
                            if fs::read_link(fd.path()).map(|t| t.to_string_lossy().starts_with("/dev/dri/")).unwrap_or(false) {
                                list.push(fd.file_name().to_string_lossy().to_string());
                            }
                        }
                    }
                    self.drm_fds.insert(pid, list);
                }
                let fds = self.drm_fds.get(&pid).cloned().unwrap_or_default();
                fds.iter().filter_map(|fd| fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")).ok()).collect()
            }
        };
        let mut clients: HashMap<String, (usize, Vec<(String, u64)>, f64)> = HashMap::new();
        for info in infos {
            let (mut pdev, mut client, mut busy, mut mem) = (String::new(), String::new(), vec![], 0.0f64);
            for line in info.lines() {
                let Some((k, v)) = line.split_once(':') else { continue };
                let v = v.trim();
                if k == "drm-pdev" {
                    pdev = v.to_string();
                } else if k == "drm-client-id" {
                    client = v.to_string();
                } else if k.starts_with("drm-engine-") && !k.starts_with("drm-engine-capacity") {
                    // busy nanoseconds of one engine; the engine busiest since the last sample counts
                    busy.push((k["drm-engine-".len()..].to_string(), v.trim_end_matches(" ns").trim().parse().unwrap_or(0)));
                } else if k == "drm-memory-vram" || k == "drm-resident-vram" || k == "drm-total-local0" {
                    let mut it = v.split_whitespace();
                    let n: f64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                    let unit = match it.next() {
                        Some("KiB") => 1024.0,
                        Some("MiB") => 1048576.0,
                        Some("GiB") => 1073741824.0,
                        _ => 1.0,
                    };
                    mem = mem.max(n * unit);
                }
            }
            let Some(gi) = self.info.gpus.iter().position(|g| g.slot == pdev && g.vendor != "NVIDIA") else { continue };
            if client.is_empty() {
                continue;
            }
            clients.insert(client, (gi, busy, mem));
        }
        for (client, (gi, busy, mem)) in clients {
            let mut most = 0u64;
            for (engine, ns) in busy {
                let key = (pid, format!("{client}/{engine}"));
                if let Some(prev) = self.prev_drm.get(&key) {
                    most = most.max(ns.saturating_sub(*prev));
                }
                self.prev_drm.insert(key, ns);
            }
            if let Some(dt) = dt {
                per_gpu[gi].0 += (most as f64 / (dt * 1e9) * 100.0).clamp(0.0, 100.0);
            }
            per_gpu[gi].1 += mem;
        }
    }

    fn procs(&mut self, dt: Option<f64>) -> (Vec<Proc>, usize) {
        let ncpu = self.info.cpu.threads.max(1) as f64;
        let mut out = Vec::with_capacity(512);
        let mut threads = 0usize;
        let mut seen = std::collections::HashSet::new();
        let amd_intel = self.info.gpus.iter().any(|g| g.vendor != "NVIDIA");
        // what only root may read about other users' processes, when the user turned it on
        let root = crate::root::read(amd_intel);
        let Ok(dir) = fs::read_dir("/proc") else { return (out, 0) };
        for e in dir.filter_map(|e| e.ok()) {
            let fname = e.file_name();
            let Some(pid) = fname.to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
            let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
            let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else { continue };
            let comm = stat[open + 1..close].to_string();
            let f: Vec<&str> = stat[close + 2..].split_whitespace().collect();
            if f.len() < 22 {
                continue;
            }
            let state = f[0].chars().next().unwrap_or('?');
            let ppid: i32 = f[1].parse().unwrap_or(0);
            let ticks: u64 = f[11].parse::<u64>().unwrap_or(0) + f[12].parse::<u64>().unwrap_or(0);
            let nthreads: u64 = f[17].parse().unwrap_or(1);
            let start_ticks: u64 = f[19].parse().unwrap_or(0);
            threads += nthreads as usize;
            if ppid == 2 || pid == 2 {
                continue; // kernel threads
            }
            let key = (pid, start_ticks);
            seen.insert(key);
            let mem = fs::read_to_string(format!("/proc/{pid}/statm"))
                .ok()
                .map(|s| {
                    let v: Vec<f64> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                    if v.len() >= 3 { ((v[1] - v[2]).max(0.0)) * self.page_size } else { 0.0 }
                })
                .unwrap_or(0.0);
            let io = fs::read_to_string(format!("/proc/{pid}/io")).ok().map(|s| {
                let mut total = 0u64;
                for l in s.lines() {
                    if let Some(v) = l.strip_prefix("read_bytes: ").or_else(|| l.strip_prefix("write_bytes: ")) {
                        total += v.trim().parse::<u64>().unwrap_or(0);
                    }
                }
                total
            });
            let io = io.or_else(|| root.as_ref()?.io.get(&pid).copied());
            let (mut cpu, mut disk) = (0.0, 0.0);
            if let (Some(prev), Some(dt)) = (self.prev_proc.get(&key), dt) {
                cpu = ticks.saturating_sub(prev.ticks) as f64 / self.clk_tck / dt * 100.0 / ncpu;
                if let (Some(a), Some(b)) = (io, prev.io) {
                    disk = a.saturating_sub(b) as f64 / dt;
                }
            }
            self.prev_proc.insert(key, ProcPrev { ticks, io });
            // read every time: launchers move a new process into its app's cgroup right after it starts
            let raw = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
            let path = raw.lines().find_map(|l| l.strip_prefix("0::")).unwrap_or("");
            let cg = match self.cgroup_cache.get(&key) {
                Some(c) if &*c.0 == path => c.clone(),
                _ => {
                    let (app, service, user) = parse_cgroup(path);
                    let c = (Arc::from(path), app.map(|s| Arc::from(s.as_str())), service.map(|s| Arc::from(s.as_str())), user);
                    self.cgroup_cache.insert(key, c.clone());
                    c
                }
            };
            if self.cmd_cache.get(&key).is_some_and(|c| c.2 != comm) {
                // the process exec()ed another program
                self.cmd_cache.remove(&key);
            }
            let (cmd, exe, _) = self
                .cmd_cache
                .entry(key)
                .and_modify(|c| {
                    // root was turned on after the process was first seen
                    if c.1.is_empty()
                        && let Some(e) = root.as_ref().and_then(|r| r.exe.get(&pid))
                    {
                        c.1 = Arc::from(e.as_str());
                    }
                })
                .or_insert_with(|| {
                    let raw = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                    let cmd = raw
                        .split(|b| *b == 0)
                        .filter(|p| !p.is_empty())
                        .map(|p| String::from_utf8_lossy(p).to_string())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let exe = fs::read_link(format!("/proc/{pid}/exe"))
                        .map(|p| p.to_string_lossy().to_string())
                        .ok()
                        .or_else(|| root.as_ref()?.exe.get(&pid).cloned())
                        .unwrap_or_default();
                    (Arc::from(cmd.as_str()), Arc::from(exe.as_str()), comm.clone())
                })
                .clone();
            let uid = fs::read_to_string(format!("/proc/{pid}/status"))
                .ok()
                .and_then(|s| {
                    s.lines().find(|l| l.starts_with("Uid:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u32>().ok())
                })
                .unwrap_or(u32::MAX);
            let user = self.users.entry(uid).or_insert_with(|| user_name(uid)).clone();
            // the kernel cuts names at 15 characters; use the program name instead
            let mut name = comm;
            if name.len() == 15 {
                if let Some(first) = cmd.split(' ').next() {
                    let base = first.rsplit('/').next().unwrap_or(first);
                    if base.starts_with(&name) {
                        name = base.to_string();
                    }
                }
            }
            let mut per_gpu = self.gpu.procs.get(&pid).cloned().unwrap_or_else(|| vec![(0.0, 0.0); self.info.gpus.len()]);
            if amd_intel {
                let from_root = root.as_ref().and_then(|r| r.drm.get(&pid)).filter(|_| uid != self.my_uid);
                self.drm_usage(pid, dt, &mut per_gpu, from_root);
            }
            let gpu = per_gpu.iter().map(|x| x.0).sum::<f64>();
            let gpu_mem = per_gpu.iter().map(|x| x.1).sum::<f64>();
            out.push(Proc {
                pid,
                ppid,
                name,
                user,
                state,
                threads: nthreads,
                cpu,
                mem,
                disk,
                gpu,
                gpu_mem,
                per_gpu,
                cgroup: cg.0.clone(),
                app_unit: cg.1,
                service: cg.2,
                user_scope: cg.3,
                container: container_of(&cg.0),
                appimage: appimage_of(&exe, &cmd),
                cmd,
                exe,
                started: self.boot_time + start_ticks as f64 / self.clk_tck,
                start_ticks,
            });
        }
        if self.prev_proc.len() > seen.len() + 64 {
            self.prev_proc.retain(|k, _| seen.contains(k));
            self.cgroup_cache.retain(|k, _| seen.contains(k));
            self.cmd_cache.retain(|k, _| seen.contains(k));
            let live: std::collections::HashSet<i32> = seen.iter().map(|k| k.0).collect();
            self.prev_drm.retain(|k, _| live.contains(&k.0));
            self.drm_fds.retain(|k, _| live.contains(k));
        }
        (out, threads)
    }
}

/// (app unit, owning service, is user scope) from a cgroup path.
/// docker-<id>.scope (Docker), libpod-<id>.scope or libpod-conmon-<id>.scope (Podman,
/// also Toolbx and Distrobox)
fn container_of(cgroup: &str) -> Option<(&'static str, Arc<str>)> {
    for part in cgroup.split('/') {
        let Some(rest) = part.strip_suffix(".scope") else { continue };
        if let Some(id) = rest.strip_prefix("docker-") {
            return Some(("Docker", Arc::from(id)));
        }
        if let Some(id) = rest.strip_prefix("libpod-conmon-").or_else(|| rest.strip_prefix("libpod-")) {
            return Some(("Podman", Arc::from(id)));
        }
    }
    None
}

/// AppImages run from a folder they mount at /tmp/.mount_<name><random>
fn appimage_of(exe: &str, cmd: &str) -> Option<Arc<str>> {
    if let Some(rest) = exe.strip_prefix("/tmp/.mount_") {
        let dir = rest.split('/').next().unwrap_or(rest);
        return Some(Arc::from(format!("/tmp/.mount_{dir}").as_str()));
    }
    let first = cmd.split(' ').next().unwrap_or("");
    if first.to_lowercase().ends_with(".appimage") {
        return Some(Arc::from(first));
    }
    None
}

/// Field 22 of /proc/<pid>/stat (start time in ticks), None when the process is gone.
pub fn start_ticks(pid: i32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat[stat.rfind(')')? + 2..].split_whitespace().nth(19)?.parse().ok()
}

/// A fingerprint of the containers that have processes (0: none).
fn containers_key(procs: &[Proc]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut ids: Vec<&str> = procs.iter().filter_map(|p| p.container.as_ref().map(|c| &*c.1)).collect();
    if ids.is_empty() {
        return 0;
    }
    ids.sort_unstable();
    ids.dedup();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ids.hash(&mut h);
    h.finish().max(1)
}

/// Docker's containers, asked from its daemon over its socket. The `docker` program is
/// only started when there is no such socket (a remote daemon, a context).
fn docker_containers() -> Result<Vec<Container>, RunError> {
    let mut sockets = vec![];
    if let Some(path) = std::env::var("DOCKER_HOST").ok().as_deref().and_then(|h| h.strip_prefix("unix://")) {
        sockets.push(path.to_string());
    }
    sockets.push("/var/run/docker.sock".into());
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        sockets.push(format!("{dir}/docker.sock"));
    }
    for path in sockets {
        if let Some(reply) = http_get_unix(&path, "/containers/json") {
            return Ok(parse_docker(&reply));
        }
    }
    cli_containers("Docker", "docker")
}

/// The body of the answer to a GET over a Unix socket; None unless the answer is "200 OK".
fn http_get_unix(socket: &str, path: &str) -> Option<Vec<u8>> {
    let mut s = std::os::unix::net::UnixStream::connect(socket).ok()?;
    s.set_read_timeout(Some(SLOW)).ok()?;
    s.set_write_timeout(Some(SLOW)).ok()?;
    // HTTP/1.0: the daemon sends the answer in one piece and closes
    s.write_all(format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n").as_bytes()).ok()?;
    let mut reply = vec![];
    s.read_to_end(&mut reply).ok()?;
    let head_end = reply.windows(4).position(|w| w == b"\r\n\r\n")?;
    let status = reply[..head_end].split(|b| *b == b'\r').next()?;
    String::from_utf8_lossy(status).split(' ').nth(1).filter(|code| *code == "200")?;
    Some(reply[head_end + 4..].to_vec())
}

fn parse_docker(json: &[u8]) -> Vec<Container> {
    let list: Vec<serde_json::Value> = serde_json::from_slice(json).unwrap_or_default();
    list.iter()
        .filter_map(|c| {
            let names: Vec<&str> = c["Names"].as_array()?.iter().filter_map(|n| n.as_str()).map(|n| n.trim_start_matches('/')).collect();
            Some(Container {
                engine: "Docker",
                id: c["Id"].as_str()?.to_string(),
                name: names.join(","),
                image: c["Image"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// Podman's containers. Podman has no daemon to ask: it keeps the list in a file,
/// which is read here. The `podman` program is only started when that file isn't
/// where it usually is (a storage folder set up elsewhere).
fn podman_containers() -> Result<Vec<Container>, RunError> {
    let home = std::env::var("HOME").unwrap_or_default();
    let data = std::env::var("XDG_DATA_HOME").ok().filter(|d| !d.is_empty()).unwrap_or(format!("{home}/.local/share"));
    let storage = format!("{data}/containers/storage");
    // one folder per storage driver: overlay-containers, btrfs-containers, vfs-containers…
    let mut found = None;
    for e in fs::read_dir(&storage).into_iter().flatten().filter_map(|e| e.ok()) {
        if e.file_name().to_string_lossy().ends_with("-containers") {
            if let Ok(json) = fs::read(e.path().join("containers.json")) {
                found.get_or_insert_with(Vec::new).extend(parse_podman(&json));
            }
        }
    }
    match found {
        Some(list) => Ok(list),
        None => cli_containers("Podman", "podman"),
    }
}

fn parse_podman(json: &[u8]) -> Vec<Container> {
    let list: Vec<serde_json::Value> = serde_json::from_slice(json).unwrap_or_default();
    list.iter()
        .filter_map(|c| {
            // "metadata" is JSON in a string; it has the image's name, "image" only its id
            let meta: serde_json::Value = c["metadata"].as_str().and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
            Some(Container {
                engine: "Podman",
                id: c["id"].as_str()?.to_string(),
                name: c["names"].as_array()?.iter().filter_map(|n| n.as_str()).collect::<Vec<_>>().join(","),
                image: meta["image-name"].as_str().filter(|n| !n.is_empty()).or(c["image"].as_str()).unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// The containers as the engine's own program lists them.
fn cli_containers(engine: &'static str, tool: &str) -> Result<Vec<Container>, RunError> {
    if which(tool).is_none() {
        return Err(RunError::Spawn);
    }
    let o = run_timeout(Command::new(tool).args(["ps", "--no-trunc", "--format", "{{.ID}}\t{{.Names}}\t{{.Image}}"]), SLOW)?;
    let mut out = vec![];
    for line in String::from_utf8_lossy(&o.stdout).lines() {
        let p: Vec<&str> = line.split('\t').collect();
        if p.len() >= 3 {
            out.push(Container { engine, id: p[0].to_string(), name: p[1].to_string(), image: p[2].to_string() });
        }
    }
    Ok(out)
}

pub fn parse_cgroup(path: &str) -> (Option<String>, Option<String>, bool) {
    let mut app = None;
    let mut service = None;
    let mut user = false;
    for part in path.split('/').filter(|p| !p.is_empty()) {
        if part.starts_with("user@") && part.ends_with(".service") {
            user = true;
            continue;
        }
        if part.starts_with("app-") && (part.ends_with(".scope") || part.ends_with(".service")) {
            app = Some(part.to_string());
        }
        if part.ends_with(".service") {
            service = Some(part.to_string());
        }
    }
    (app, service, user)
}

fn mem() -> MemSnap {
    let mut m: HashMap<String, f64> = HashMap::new();
    for line in fs::read_to_string("/proc/meminfo").unwrap_or_default().lines() {
        if let Some((k, v)) = line.split_once(':') {
            let kb: f64 = v.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
            m.insert(k.to_string(), kb * 1024.0);
        }
    }
    let g = |k: &str| m.get(k).copied().unwrap_or(0.0);
    MemSnap {
        total: g("MemTotal"),
        used: g("MemTotal") - g("MemAvailable"),
        available: g("MemAvailable"),
        cached: g("Cached") + g("SReclaimable"),
        buffers: g("Buffers"),
        committed: g("Committed_AS"),
        dirty: g("Dirty"),
        shared: g("Shmem"),
        swap_total: g("SwapTotal"),
        swap_used: g("SwapTotal") - g("SwapFree"),
        zram: zram_devices(),
        swaps: swap_areas(),
        zswap: (read("/sys/module/zswap/parameters/enabled").as_deref() == Some("Y") || g("Zswapped") > 0.0)
            .then(|| (g("Zswap"), g("Zswapped"))),
        module_temps: module_temps(),
    }
}

/// Temperatures of the memory modules that have a sensor: DDR5 (the spd5118
/// driver) and DDR4 with a thermal sensor (jc42). Each module sits at its own
/// SMBus address, which ties it to the module's SPD.
fn module_temps() -> Vec<(String, f64)> {
    let mut found: Vec<(String, f64)> = vec![];
    let Ok(dir) = fs::read_dir("/sys/class/hwmon") else { return vec![] };
    for e in dir.filter_map(|e| e.ok()) {
        let p = e.path();
        let name = read(&format!("{}/name", p.display())).unwrap_or_default();
        if name != "spd5118" && name != "jc42" {
            continue;
        }
        let Some(t) = read_i64(&format!("{}/temp1_input", p.display())) else { continue };
        // device -> …/<bus>-00<addr>, e.g. 13-0051
        let dev = fs::read_link(p.join("device")).ok().and_then(|l| l.file_name().map(|f| f.to_string_lossy().to_string())).unwrap_or_default();
        let (bus, addr) = dev.split_once('-').unwrap_or(("0", "0"));
        let mut addr = u32::from_str_radix(addr, 16).unwrap_or(0);
        // a DDR4 sensor (jc42) sits at 0x18+n, its module's SPD at 0x50+n
        if name == "jc42" && (0x18..0x20).contains(&addr) {
            addr = addr - 0x18 + 0x50;
        }
        found.push((format!("{bus}-{addr:04x}"), t as f64 / 1000.0));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// A temperature from a hwmon folder by its label ("edge", "junction", "mem").
fn hwmon_temp(hw: &str, label: &str) -> Option<f64> {
    (1..=8).find_map(|i| {
        (read(&format!("{hw}/temp{i}_label")).as_deref() == Some(label))
            .then(|| read_i64(&format!("{hw}/temp{i}_input")))
            .flatten()
            .map(|t| t as f64 / 1000.0)
    })
}

fn page_size() -> f64 {
    let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if p > 0 { p as f64 } else { 4096.0 }
}

fn zram_devices() -> Vec<ZramSnap> {
    let mut names: Vec<String> = fs::read_dir("/sys/block")
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    names.retain(|n| n.starts_with("zram"));
    names.sort();
    names
        .into_iter()
        .filter_map(|n| {
            let base = format!("/sys/block/{n}");
            let disksize = read_u64(&format!("{base}/disksize")).unwrap_or(0) as f64;
            if disksize == 0.0 {
                return None; // set up but not in use
            }
            // the algorithm in use is the one in [brackets]
            let algos = read(&format!("{base}/comp_algorithm")).unwrap_or_default();
            let algorithm = algos
                .split_whitespace()
                .find(|a| a.starts_with('['))
                .map(|a| a.trim_matches(|c| c == '[' || c == ']').to_string())
                .unwrap_or(algos);
            let mm: Vec<f64> = read(&format!("{base}/mm_stat"))
                .unwrap_or_default()
                .split_whitespace()
                .map(|x| x.parse().unwrap_or(0.0))
                .collect();
            let at = |i: usize| mm.get(i).copied().unwrap_or(0.0);
            Some(ZramSnap {
                name: n,
                algorithm,
                disksize,
                orig: at(0),
                compr: at(1),
                mem_used: at(2),
                mem_limit: at(3),
                same_pages: at(5) * page_size(),
            })
        })
        .collect()
}

fn swap_areas() -> Vec<SwapArea> {
    fs::read_to_string("/proc/swaps")
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            if p.len() < 5 {
                return None;
            }
            let name = p[0].replace("\\040", " ");
            Some(SwapArea {
                kind: if name.starts_with("/dev/zram") { "zram".into() } else { p[1].to_string() },
                name,
                size: p[2].parse::<f64>().unwrap_or(0.0) * 1024.0,
                used: p[3].parse::<f64>().unwrap_or(0.0) * 1024.0,
                priority: p[4].parse().unwrap_or(0),
            })
        })
        .collect()
}

fn first_hwmon(dev: &str) -> Option<String> {
    let d = fs::read_dir(format!("{dev}/hwmon")).ok()?;
    d.filter_map(|e| e.ok()).next().map(|e| e.path().to_string_lossy().to_string())
}

fn hwmons() -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = fs::read_dir("/sys/class/hwmon")
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| {
                    let p = e.path().to_string_lossy().to_string();
                    let name = read(&format!("{p}/name")).unwrap_or_default();
                    (p, name)
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn find_cpu_temp() -> Option<String> {
    let mons = hwmons();
    for want in ["k10temp", "coretemp", "zenpower", "cpu_thermal"] {
        if let Some((p, _)) = mons.iter().find(|(_, n)| n == want) {
            return Some(format!("{p}/temp1_input"));
        }
    }
    None
}

fn fans() -> Vec<FanSnap> {
    let mut out = vec![];
    for (p, chip) in hwmons() {
        if chip == "amdgpu" || chip == "nouveau" {
            continue;
        }
        for i in 1..=12 {
            let Some(rpm) = read_u64(&format!("{p}/fan{i}_input")) else { continue };
            if rpm == 0 {
                continue;
            }
            let label = read(&format!("{p}/fan{i}_label")).unwrap_or(format!("Fan {i}"));
            let pwm = read_u64(&format!("{p}/pwm{i}")).filter(|v| *v <= 255).map(|v| v as u8);
            let pwm_mode = read_u64(&format!("{p}/pwm{i}_enable")).map(|v| v.min(255) as u8);
            out.push(FanSnap { id: format!("{chip}-{i}"), label, chip: chip.clone(), rpm: rpm as f64, pwm, pwm_mode });
        }
    }
    out
}

fn battery() -> Option<BatterySnap> {
    for e in fs::read_dir("/sys/class/power_supply").ok()?.filter_map(|e| e.ok()) {
        let p = e.path().to_string_lossy().to_string();
        if read(&format!("{p}/type")).as_deref() != Some("Battery") {
            continue;
        }
        if read(&format!("{p}/scope")).as_deref() == Some("Device") {
            continue; // a mouse or keyboard
        }
        return Some(BatterySnap {
            percent: read_u64(&format!("{p}/capacity")).unwrap_or(0) as f64,
            status: read(&format!("{p}/status")).unwrap_or_default(),
        });
    }
    None
}

/// systemd, asked over D-Bus on a connection that stays open (the system's, or the user's own).
struct Systemd {
    user: bool,
    conn: Option<zbus::blocking::Connection>,
}

impl Systemd {
    fn new(user: bool) -> Self {
        Systemd { user, conn: None }
    }

    /// Every service systemd has loaded, like `systemctl list-units --type=service --all`.
    /// None when systemd didn't answer in time (the last list stays).
    fn list_services(&mut self) -> Option<Vec<Unit>> {
        use zbus::blocking::connection::Builder;
        if self.conn.is_none() {
            let builder = if self.user { Builder::session() } else { Builder::system() };
            // no such bus: nothing to list
            let Ok(conn) = builder.and_then(|b| b.method_timeout(SLOW).build()) else { return Some(vec![]) };
            self.conn = Some(conn);
        }
        // (name, description, load state, active state, sub state, followed unit, path, job id, job type, job path)
        type Row = (String, String, String, String, String, String, zbus::zvariant::OwnedObjectPath, u32, String, zbus::zvariant::OwnedObjectPath);
        let reply = self.conn.as_ref()?.call_method(
            Some("org.freedesktop.systemd1"),
            "/org/freedesktop/systemd1",
            Some("org.freedesktop.systemd1.Manager"),
            "ListUnitsByPatterns",
            &(Vec::<&str>::new(), vec!["*.service"]),
        );
        match reply.and_then(|r| r.body().deserialize::<Vec<Row>>()) {
            Ok(rows) => {
                let mut units: Vec<Unit> =
                    rows.into_iter().map(|r| Unit { unit: r.0, description: r.1, active: r.3, sub: r.4 }).collect();
                units.sort_by(|a, b| a.unit.cmp(&b.unit));
                Some(units)
            }
            // systemd said no (or isn't there): nothing to list
            Err(zbus::Error::MethodError(..)) => Some(vec![]),
            Err(_) => {
                self.conn = None; // connect again next time
                None
            }
        }
    }
}

fn load_users() -> HashMap<u32, String> {
    let mut m = HashMap::new();
    for line in fs::read_to_string("/etc/passwd").unwrap_or_default().lines() {
        let p: Vec<&str> = line.split(':').collect();
        if p.len() > 2 {
            if let Ok(uid) = p[2].parse() {
                m.insert(uid, p[0].to_string());
            }
        }
    }
    m
}

fn user_name(uid: u32) -> String {
    unsafe {
        let pw = libc::getpwuid(uid);
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            return std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().to_string();
        }
    }
    uid.to_string()
}

/// interface -> (first IPv4, first IPv6)
fn interface_addresses() -> HashMap<String, (Option<String>, Option<String>)> {
    let mut out: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 {
            return out;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() && !ifa.ifa_name.is_null() {
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().to_string();
                let family = (*ifa.ifa_addr).sa_family as i32;
                let entry = out.entry(name).or_default();
                if family == libc::AF_INET && entry.0.is_none() {
                    let sa = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = std::net::Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr));
                    entry.0 = Some(ip.to_string());
                } else if family == libc::AF_INET6
                    // keep looking while there's only a link-local (fe80::) address
                    && entry.1.as_ref().and_then(|a| a.parse::<std::net::Ipv6Addr>().ok()).is_none_or(|a| a.is_unicast_link_local())
                {
                    let sa = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    let ip = std::net::Ipv6Addr::from(sa.sin6_addr.s6_addr);
                    if entry.1.is_none() || !ip.is_unicast_link_local() {
                        entry.1 = Some(ip.to_string());
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(ifap);
    }
    out
}

pub fn now_epoch() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// block device name (e.g. "nvme0n1p3", "dm-0") -> (fstype, mount points)
fn mount_table() -> HashMap<String, (String, Vec<String>)> {
    let mut m: HashMap<String, (String, Vec<String>)> = HashMap::new();
    for line in fs::read_to_string("/proc/self/mounts").unwrap_or_default().lines() {
        let p: Vec<&str> = line.split_whitespace().collect();
        if p.len() < 3 || !p[0].starts_with("/dev/") {
            continue;
        }
        // /dev/mapper/<name> and /dev/disk/... are links to the real device
        let dev = fs::canonicalize(p[0]).map(|x| x.to_string_lossy().to_string()).unwrap_or(p[0].to_string());
        let name = dev.trim_start_matches("/dev/").to_string();
        let mount = p[1].replace("\\040", " ");
        let e = m.entry(name).or_insert_with(|| (p[2].to_string(), vec![]));
        if !e.1.contains(&mount) {
            e.1.push(mount);
        }
    }
    m
}

fn udev_props(dev: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(majmin) = read(&format!("/sys/class/block/{dev}/dev")) else { return out };
    for line in fs::read_to_string(format!("/run/udev/data/b{majmin}")).unwrap_or_default().lines() {
        if let Some(kv) = line.strip_prefix("E:") {
            if let Some((k, v)) = kv.split_once('=') {
                out.insert(k.to_string(), v.to_string());
            }
        }
    }
    out
}

fn statvfs(path: &str) -> Option<(f64, f64, f64)> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let f = st.f_frsize as f64;
    let total = st.f_blocks as f64 * f;
    let used = (st.f_blocks as f64 - st.f_bfree as f64) * f;
    let free = st.f_bavail as f64 * f;
    (total > 0.0).then_some((total, used, free))
}

/// The friendliest of several mount points of one file system.
fn best_mount(mounts: &[String]) -> Option<&String> {
    for want in ["/", "/var/home", "/home", "/sysroot"] {
        if let Some(m) = mounts.iter().find(|m| m.as_str() == want) {
            return Some(m);
        }
    }
    mounts.iter().min_by_key(|m| m.len())
}

fn partitions(disk: &str, mounts: &HashMap<String, (String, Vec<String>)>) -> Vec<PartSnap> {
    let mut names: Vec<String> = fs::read_dir(format!("/sys/block/{disk}"))
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    names.retain(|n| n.starts_with(disk) && fs::metadata(format!("/sys/block/{disk}/{n}/partition")).is_ok());
    names.sort_by_key(|n| read_u64(&format!("/sys/block/{disk}/{n}/partition")).unwrap_or(0));
    // a whole disk formatted without partitions
    if names.is_empty() && (mounts.contains_key(disk) || !udev_props(disk).get("ID_FS_TYPE").map(|s| s.is_empty()).unwrap_or(true)) {
        names.push(disk.to_string());
    }
    names
        .into_iter()
        .map(|n| {
            let size = read_u64(&format!("/sys/class/block/{n}/size")).unwrap_or(0) as f64 * 512.0;
            let props = udev_props(&n);
            // encrypted or LVM partitions are mounted through the device holding them
            let mut devs = vec![n.clone()];
            if let Ok(h) = fs::read_dir(format!("/sys/class/block/{n}/holders")) {
                devs.extend(h.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()));
            }
            let mut mnts = vec![];
            let mut fstype = props.get("ID_FS_TYPE").cloned().unwrap_or_default();
            for d in &devs {
                if let Some((t, m)) = mounts.get(d) {
                    if fstype.is_empty() || fstype == "crypto_LUKS" {
                        fstype = if fstype == "crypto_LUKS" { format!("{t} (encrypted)") } else { t.clone() };
                    }
                    mnts.extend(m.iter().cloned());
                }
            }
            if fstype == "fuseblk" {
                fstype = props.get("ID_FS_TYPE").cloned().unwrap_or(fstype);
            }
            let space = best_mount(&mnts).and_then(|m| statvfs(m));
            PartSnap {
                name: n,
                size,
                label: crate::util::unescape_unit(
                    &props.get("ID_FS_LABEL_ENC").or_else(|| props.get("ID_FS_LABEL")).or_else(|| props.get("ID_PART_ENTRY_NAME")).cloned().unwrap_or_default(),
                ),
                fstype,
                mounts: mnts,
                space,
            }
        })
        .collect()
}

/// The drive's hwmon folder: NVMe puts it at device/hwmonN, drivetemp at device/hwmon/hwmonN.
fn disk_hwmon(disk: &str) -> Option<String> {
    for base in [format!("/sys/block/{disk}/device"), format!("/sys/block/{disk}/device/hwmon")] {
        if let Ok(d) = fs::read_dir(&base) {
            for e in d.filter_map(|e| e.ok()) {
                let n = e.file_name().to_string_lossy().to_string();
                if n.starts_with("hwmon") && n.len() > 5 {
                    return Some(e.path().to_string_lossy().to_string());
                }
            }
        }
    }
    None
}

/// (main temperature, hottest other sensor) in °C
fn disk_temps(disk: &str) -> (Option<f64>, Option<f64>) {
    let Some(h) = disk_hwmon(disk) else { return (None, None) };
    let main = read_i64(&format!("{h}/temp1_input")).map(|t| t as f64 / 1000.0);
    let others = (2..=8)
        .filter_map(|i| read_i64(&format!("{h}/temp{i}_input")))
        .map(|t| t as f64 / 1000.0)
        .filter(|t| *t > -50.0 && *t < 200.0)
        .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))));
    (main.filter(|t| *t > -50.0 && *t < 200.0), others)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crashed_reader_starts_again() {
        let sh = Arc::new(Shared::new(100, false));
        let runs = Arc::new(AtomicU64::new(0));
        let r = runs.clone();
        spawn("test-reader", &sh, move |sh| {
            if r.fetch_add(1, Ordering::Relaxed) == 0 {
                panic!("first run crashes (expected in this test)");
            }
            while !sh.stop.load(Ordering::Relaxed) {
                let t0 = Instant::now();
                pace(sh, Source::Services, t0, Duration::from_millis(20), true, None);
            }
        });
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        assert_eq!(sh.restarts.load(Ordering::Relaxed), 1);
        // the sampler never ran here, so it is the one reported as overdue
        std::thread::sleep(Duration::from_millis(1200));
        let stale: Vec<Source> = sh.stale().into_iter().map(|x| x.0).collect();
        assert!(stale.contains(&Source::Sampler) && !stale.contains(&Source::Services) && !stale.contains(&Source::Gpu), "{stale:?}");
        sh.stop.store(true, Ordering::Relaxed);
    }
    #[test]
    fn container_lists() {
        let docker = br#"[{"Id":"abc123","Names":["/web","/alias"],"Image":"nginx:latest","State":"running"}]"#;
        let c = parse_docker(docker);
        assert_eq!((c[0].id.as_str(), c[0].name.as_str(), c[0].image.as_str()), ("abc123", "web,alias", "nginx:latest"));
        let podman = br#"[{"id":"d33f","names":["box"],"image":"9eef","metadata":"{\"image-name\":\"fedora-toolbox:latest\",\"name\":\"box\"}"},
                          {"id":"6a51","names":["bare"],"image":"9eef","metadata":"{}"}]"#;
        let c = parse_podman(podman);
        assert_eq!((c[0].id.as_str(), c[0].name.as_str(), c[0].image.as_str()), ("d33f", "box", "fedora-toolbox:latest"));
        assert_eq!(c[1].image, "9eef");
        assert!(parse_docker(b"not json").is_empty() && parse_podman(b"").is_empty());
    }

    #[test]
    fn container_fingerprint() {
        let proc_in = |id: &str| Proc { container: Some(("Podman", Arc::from(id))), ..Default::default() };
        assert_eq!(containers_key(&[Proc::default()]), 0);
        let one = containers_key(&[proc_in("a"), proc_in("a")]);
        assert!(one != 0 && one == containers_key(&[proc_in("a")]));
        assert_ne!(one, containers_key(&[proc_in("a"), proc_in("b")]));
        assert_eq!(containers_key(&[proc_in("b"), proc_in("a")]), containers_key(&[proc_in("a"), proc_in("b")]));
    }

    /// Compares the direct readers with the command-line tools on this computer:
    /// `cargo test -- --ignored --nocapture` (needs systemd; Docker, Podman and NVIDIA when present).
    #[test]
    #[ignore]
    fn same_as_the_command_line_tools() {
        for user in [false, true] {
            let mut cmd = Command::new("systemctl");
            if user {
                cmd.arg("--user");
            }
            cmd.args(["list-units", "--type=service", "--all", "--output=json", "--no-pager"]);
            let mut cli: Vec<Unit> = serde_json::from_slice(&run_timeout(&mut cmd, SLOW).unwrap().stdout).unwrap();
            cli.sort_by(|a, b| a.unit.cmp(&b.unit));
            let bus = Systemd::new(user).list_services().unwrap();
            let key = |u: &Unit| (u.unit.clone(), u.active.clone(), u.sub.clone(), u.description.clone());
            println!("services (user: {user}): {} over D-Bus, {} from systemctl", bus.len(), cli.len());
            assert_eq!(bus.iter().map(key).collect::<Vec<_>>(), cli.iter().map(key).collect::<Vec<_>>());
        }
        for (name, direct, cli) in [
            ("docker", docker_containers(), cli_containers("Docker", "docker")),
            ("podman", podman_containers(), cli_containers("Podman", "podman")),
        ] {
            let Ok(cli) = cli else { continue };
            let direct = direct.unwrap();
            println!("{name}: {} read directly, {} running according to `{name} ps`", direct.len(), cli.len());
            // the direct list may also hold stopped containers; every running one must be in it, same name and image
            for c in &cli {
                let d = direct.iter().find(|d| d.id == c.id).unwrap_or_else(|| panic!("{name} container {} is missing", c.name));
                assert_eq!((&d.name, &d.image), (&c.name, &c.image));
            }
        }
        let info = load_static();
        if let Some(mut nvidia) = Nvidia::open(&info) {
            let (mut snaps, mut procs) = (HashMap::new(), HashMap::new());
            let busy = nvidia.read(&info, &mut snaps, &mut procs);
            println!("nvidia (busy: {busy}): {snaps:#?}");
            let mut procs: Vec<_> = procs.into_iter().collect();
            procs.sort_by_key(|p| p.0);
            println!("nvidia processes: {procs:?}");
            assert_eq!(snaps.len(), info.gpus.iter().filter(|g| g.vendor == "NVIDIA").count());
        }
    }
}
