//! Things the user can do: signal processes, control services, read service
//! details and logs, and add the app to the desktop's app menu.

use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// Actions still running, for the "Stopping X…" indicator. Shared between the
/// window and the threads doing the work.
#[derive(Clone, Default)]
pub struct Pending(Arc<Mutex<Vec<(u64, String, String)>>>);

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl Pending {
    /// Marks `key` (a row) busy with `text` until the returned guard is dropped.
    pub fn begin(&self, key: &str, text: String) -> Busy {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        self.0.lock().unwrap().push((id, key.to_string(), text));
        Busy { pending: self.clone(), id }
    }
    /// the texts of the running actions, oldest first
    pub fn texts(&self) -> Vec<String> {
        self.0.lock().unwrap().iter().map(|p| p.2.clone()).collect()
    }
    pub fn is_busy(&self, key: &str) -> bool {
        self.0.lock().unwrap().iter().any(|p| p.1 == key)
    }
    pub fn any_starting_with(&self, prefix: &str) -> bool {
        self.0.lock().unwrap().iter().any(|p| p.1.starts_with(prefix))
    }
}

/// Removes its action from the pending list when dropped.
pub struct Busy {
    pending: Pending,
    id: u64,
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.pending.0.lock().unwrap().retain(|p| p.0 != self.id);
    }
}

pub enum Msg {
    Toast(String),
    ServiceDetails { unit: String, props: Vec<(String, String)>, log: String },
    /// an action needs to run as root and sudo wants the user's password
    NeedPassword(Elevate),
    /// SMART health of a disk read with smartctl (when UDisks isn't there)
    Health(String, crate::health::DiskHealth),
    /// the memory slots, read from the firmware with dmidecode
    MemorySlots(Vec<crate::dimm::Slot>),
    /// the answer to "Check for updates" from the menu
    UpdateChecked(Result<crate::update::Release, String>),
    /// a newer release is on GitHub
    UpdateAvailable(crate::update::Release),
    /// the new version was downloaded and put in place of the AppImage
    UpdateInstalled(String),
    UpdateFailed(String),
}

/// What to stop or signal: a process, an app (all its processes) or a container.
#[derive(Clone, Debug)]
pub struct Target {
    /// the row it came from, to show it as busy
    pub key: String,
    pub name: String,
    /// (pid, start time in ticks): a pid whose start time changed now belongs to
    /// another process and is left alone
    pub pids: Vec<(i32, u64)>,
    /// (engine, container id) when the target is a whole Docker or Podman container
    pub container: Option<(&'static str, String)>,
}

/// A command that has to run as root, waiting for the user's sudo password.
#[derive(Clone, Debug)]
pub struct Elevate {
    /// the row it came from, and "Stopping dagger-engine", for the busy indicator
    pub key: String,
    pub progress: String,
    /// "stop dagger-engine", for the dialog and error messages
    pub what: String,
    pub argv: Vec<String>,
    /// the toast when it worked
    pub done: String,
    /// set when the previous password was wrong
    pub error: Option<String>,
    /// what to do with the outcome
    pub then: Then,
}

#[derive(Clone, Debug)]
pub enum Then {
    /// say how it went in a toast
    Toast,
    /// the command is smartctl for this disk: turn its output into its health
    Smart(String),
    /// the command is dmidecode: turn its output into the memory slots
    Slots,
    /// the command is the root reader (crate::root): keep it running
    RootReader,
}

/// Sends `sig` to every pid that still is the same process. Gone processes are
/// ignored. Returns the pids that belong to another user (EPERM).
pub fn signal(pids: &[(i32, u64)], sig: i32) -> Result<(), Vec<i32>> {
    let mut denied = vec![];
    for &(pid, started) in pids {
        if crate::sys::start_ticks(pid) != Some(started) {
            continue;
        }
        let r = unsafe { libc::kill(pid, sig) };
        if r != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) {
            denied.push(pid);
        }
    }
    if denied.is_empty() { Ok(()) } else { Err(denied) }
}

pub fn signal_name(sig: i32) -> &'static str {
    match sig {
        libc::SIGTERM => "SIGTERM",
        libc::SIGKILL => "SIGKILL",
        libc::SIGSTOP => "SIGSTOP",
        libc::SIGCONT => "SIGCONT",
        libc::SIGINT => "SIGINT",
        libc::SIGHUP => "SIGHUP",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGUSR2 => "SIGUSR2",
        _ => "signal",
    }
}

fn verb(sig: i32) -> &'static str {
    match sig {
        libc::SIGTERM => "stop",
        libc::SIGKILL => "force stop",
        libc::SIGSTOP => "suspend",
        libc::SIGCONT => "continue",
        _ => "signal",
    }
}

/// "Stopping dagger-engine"
pub fn progress_text(name: &str, sig: i32) -> String {
    match sig {
        libc::SIGTERM => format!("Stopping {name}"),
        libc::SIGKILL => format!("Force stopping {name}"),
        libc::SIGSTOP => format!("Suspending {name}"),
        libc::SIGCONT => format!("Resuming {name}"),
        _ => format!("Sending {} to {name}", signal_name(sig)),
    }
}

fn done_text(name: &str, sig: i32) -> String {
    match sig {
        libc::SIGTERM => format!("Asked {name} to stop"),
        libc::SIGKILL => format!("Force stopped {name}"),
        libc::SIGSTOP => format!("Suspended {name}"),
        libc::SIGCONT => format!("Continued {name}"),
        _ => format!("Sent {} to {name}", signal_name(sig)),
    }
}

/// `docker stop <id>` and friends: the engine's way to do what the signal means,
/// so restart policies and the engine's own state stay right.
fn container_argv(engine: &str, id: &str, sig: i32) -> Vec<String> {
    let tool = if engine == "Docker" { "docker" } else { "podman" };
    let mut v = vec![tool.to_string()];
    match sig {
        libc::SIGTERM => v.push("stop".into()),
        libc::SIGKILL => v.push("kill".into()),
        libc::SIGSTOP => v.push("pause".into()),
        libc::SIGCONT => v.push("unpause".into()),
        _ => v.extend(["kill".into(), "--signal".into(), signal_name(sig).into()]),
    }
    v.push(id.to_string());
    v
}

fn kill_argv(sig: i32, pids: &[i32]) -> Vec<String> {
    let mut v = vec!["kill".to_string(), format!("-{sig}"), "--".into()];
    v.extend(pids.iter().map(|p| p.to_string()));
    v
}

/// Runs a host program and returns its error output when it fails.
fn run(argv: &[String]) -> Result<(), String> {
    run_with_input(argv, None)
}

fn run_with_input(argv: &[String], input: Option<&str>) -> Result<(), String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .env("LC_ALL", "C")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(text.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let line = err.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").to_string();
    Err(if line.is_empty() { format!("{} failed ({})", argv[0], out.status) } else { line })
}

/// Whether the user may use sudo: a member of the usual admin groups.
fn is_sudoer() -> bool {
    let Ok(out) = Command::new("id").arg("-Gn").output() else { return false };
    String::from_utf8_lossy(&out.stdout).split_whitespace().any(|g| matches!(g, "wheel" | "sudo" | "admin"))
}

/// Stops, suspends or signals `t` in a thread; the outcome comes back as a toast,
/// or as a password request when it needs root.
///
/// 1. a container is handed to its engine (`docker stop`, `podman pause`, …);
/// 2. otherwise the processes get the signal directly;
/// 3. what is left (another user's processes, a root container) runs through
///    `sudo` (asking for the password in the app) or, for non-sudoers, `pkexec`.
///
/// Nothing of Task Center itself runs as root: inside an AppImage root couldn't
/// even read the program's files (the mount is private to the user).
pub fn act(t: Target, sig: i32, pending: &Pending, tx: Sender<Msg>, wake: impl Fn() + Send + 'static) {
    let busy = pending.begin(&t.key, format!("{}…", progress_text(&t.name, sig)));
    wake();
    std::thread::spawn(move || {
        let text = act_blocking(&t, sig, &tx);
        drop(busy);
        if let Some(text) = text {
            let _ = tx.send(Msg::Toast(text));
        }
        wake();
    });
}

fn act_blocking(t: &Target, sig: i32, tx: &Sender<Msg>) -> Option<String> {
    let name = &t.name;
    let done = done_text(name, sig);
    let what = format!("{} {name}", verb(sig));
    let mut argv = None;
    if let Some((engine, id)) = &t.container {
        let a = container_argv(engine, id, sig);
        if crate::util::which(&a[0]).is_some() {
            match run(&a) {
                Ok(()) => return Some(done),
                // e.g. a root container or no access to the Docker socket: try again as root
                Err(_) => argv = Some(a),
            }
        }
    }
    let argv = match argv {
        Some(a) => a,
        None => match signal(&t.pids, sig) {
            Ok(()) => return Some(done),
            Err(denied) => kill_argv(sig, &denied),
        },
    };
    elevate(Elevate { key: t.key.clone(), progress: progress_text(name, sig), what, argv, done, error: None, then: Then::Toast }, tx)
}

/// Runs `e` as root without asking, if sudo allows it; asks for the password
/// (sudoers) or lets pkexec ask (everyone else). Returns the toast, if any.
fn elevate(e: Elevate, tx: &Sender<Msg>) -> Option<String> {
    let msg = if unsafe { libc::geteuid() } == 0 {
        // already root (e.g. inside a container)
        run_as_root(&e, &[])
    } else if crate::util::which("sudo").is_some() && run(&["sudo".into(), "-n".into(), "true".into()]).is_ok() {
        // already allowed without a password (NOPASSWD or a recent sudo in this session)
        run_as_root(&e, &["sudo", "-n", "--"])
    } else if crate::util::which("sudo").is_some() && is_sudoer() {
        Msg::NeedPassword(e)
    } else if crate::util::which("pkexec").is_some() {
        // the desktop's own password dialog (polkit)
        run_as_root(&e, &["pkexec", "--"])
    } else {
        Msg::Toast(format!("Not allowed to {}: it needs administrator rights", e.what))
    };
    match msg {
        Msg::Toast(t) => Some(t),
        other => {
            let _ = tx.send(other);
            None
        }
    }
}

/// Runs `e.argv` behind `prefix` (sudo or pkexec) and says how it went.
fn run_as_root(e: &Elevate, prefix: &[&str]) -> Msg {
    let mut a: Vec<String> = prefix.iter().map(|s| s.to_string()).collect();
    a.extend(e.argv.iter().cloned());
    match &e.then {
        Then::Toast => Msg::Toast(match run(&a) {
            Ok(()) => e.done.clone(),
            Err(err) => format!("Could not {}: {err}", e.what),
        }),
        Then::Slots => match run_stdout(&a) {
            Ok(out) => match crate::dimm::parse_dmidecode(&out) {
                slots if !slots.is_empty() => Msg::MemorySlots(slots),
                _ => Msg::Toast("The firmware doesn't list the memory slots".into()),
            },
            Err(err) => Msg::Toast(format!("Could not {}: {err}", e.what)),
        },
        Then::RootReader => Msg::Toast(match crate::root::start(prefix) {
            Ok(()) => "Showing all processes' details, read as administrator".into(),
            Err(err) => format!("Could not {}: {err}", e.what),
        }),
        Then::Smart(disk) => match run_stdout(&a) {
            Ok(out) => match crate::health::from_smartctl(&out) {
                Some(h) => Msg::Health(disk.clone(), h),
                None => Msg::Toast(format!("{disk} doesn't report SMART health")),
            },
            Err(err) => Msg::Toast(format!("Could not {}: {err}", e.what)),
        },
    }
}

/// Runs a program and returns what it printed. Its exit code is ignored
/// (smartctl uses it for warnings), only an empty output counts as failing.
fn run_stdout(argv: &[String]) -> Result<String, String> {
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.trim().is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("no output").to_string());
    }
    Ok(text)
}

/// Reads a disk's SMART data with smartctl as root (for systems without UDisks).
pub fn read_smart(disk: String, pending: &Pending, tx: Sender<Msg>, wake: impl Fn() + Send + 'static) {
    let busy = pending.begin(&format!("smart:{disk}"), format!("Reading SMART of {disk}…"));
    wake();
    std::thread::spawn(move || {
        let e = Elevate {
            key: format!("smart:{disk}"),
            progress: format!("Reading SMART of {disk}"),
            what: format!("read the SMART data of {disk}"),
            argv: crate::health::smartctl_argv(&disk),
            done: String::new(),
            error: None,
            then: Then::Smart(disk),
        };
        let toast = elevate(e, &tx);
        drop(busy);
        if let Some(t) = toast {
            let _ = tx.send(Msg::Toast(t));
        }
        wake();
    });
}

/// Starts reading other users' processes' details as root (crate::root).
pub fn read_as_root(pending: &Pending, tx: Sender<Msg>, wake: impl Fn() + Send + 'static) {
    let busy = pending.begin("root", "Reading all processes as administrator…".into());
    wake();
    std::thread::spawn(move || {
        let e = Elevate {
            key: "root".into(),
            progress: "Reading all processes".into(),
            what: "read the disk use and program of other users' processes".into(),
            argv: crate::root::argv(),
            done: String::new(),
            error: None,
            then: Then::RootReader,
        };
        let toast = elevate(e, &tx);
        drop(busy);
        if let Some(t) = toast {
            let _ = tx.send(Msg::Toast(t));
        }
        wake();
    });
}

/// Reads the memory slots from the firmware (dmidecode, as root).
pub fn read_slots(pending: &Pending, tx: Sender<Msg>, wake: impl Fn() + Send + 'static) {
    let Some(dmidecode) = crate::util::which("dmidecode") else {
        let _ = tx.send(Msg::Toast("dmidecode isn't installed (package dmidecode)".into()));
        wake();
        return;
    };
    let busy = pending.begin("slots", "Reading the memory slots…".into());
    wake();
    std::thread::spawn(move || {
        let e = Elevate {
            key: "slots".into(),
            progress: "Reading the memory slots".into(),
            what: "read the memory slots".into(),
            argv: vec![dmidecode, "-q".into(), "-t".into(), "17".into()],
            done: String::new(),
            error: None,
            then: Then::Slots,
        };
        let toast = elevate(e, &tx);
        drop(busy);
        if let Some(t) = toast {
            let _ = tx.send(Msg::Toast(t));
        }
        wake();
    });
}

/// Runs `e` with `sudo`, giving it `password`. A wrong password comes back as a
/// new password request carrying the error.
pub fn run_elevated(mut e: Elevate, password: String, pending: &Pending, tx: Sender<Msg>, wake: impl Fn() + Send + 'static) {
    let busy = pending.begin(&e.key, format!("{} as administrator…", e.progress));
    wake();
    std::thread::spawn(move || {
        // check the password first, so a failing command isn't taken for a wrong password
        let check = run_with_input(
            &["sudo".into(), "-S".into(), "-p".into(), "".into(), "-v".into()],
            Some(&password),
        );
        drop(password);
        let msg = match check {
            Err(_) => {
                e.error = Some("Wrong password. Try again.".into());
                Msg::NeedPassword(e)
            }
            Ok(()) => run_as_root(&e, &["sudo", "-n", "--"]),
        };
        drop(busy);
        let _ = tx.send(msg);
        wake();
    });
}

/// method: StartUnit, StopUnit or RestartUnit. Runs in a thread; the answer
/// comes back as a toast. The desktop asks for a password when it is needed.
pub fn control_service(unit: String, user: bool, method: &'static str, pending: &Pending, tx: Sender<Msg>, wake: impl Fn() + Send + 'static) {
    let doing = match method {
        "StartUnit" => "Starting",
        "StopUnit" => "Stopping",
        _ => "Restarting",
    };
    let busy = pending.begin(&format!("svc:{unit}"), format!("{doing} {unit}…"));
    wake();
    std::thread::spawn(move || {
        let verb = match method {
            "StartUnit" => "Started",
            "StopUnit" => "Stopped",
            _ => "Restarted",
        };
        let res = (|| -> zbus::Result<()> {
            let conn = if user { zbus::blocking::Connection::session()? } else { zbus::blocking::Connection::system()? };
            let proxy = zbus::blocking::Proxy::new(
                &conn,
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
            )?;
            let _: Option<zbus::zvariant::OwnedObjectPath> = proxy.call_with_flags(
                method,
                zbus::proxy::MethodFlags::AllowInteractiveAuth.into(),
                &(unit.as_str(), "replace"),
            )?;
            Ok(())
        })();
        let text = match res {
            Ok(()) => format!("{verb} {unit}"),
            Err(zbus::Error::MethodError(_, Some(msg), _)) => format!("Could not change {unit}: {msg}"),
            Err(e) => format!("Could not change {unit}: {e}"),
        };
        drop(busy);
        let _ = tx.send(Msg::Toast(text));
        wake();
    });
}

pub fn load_service_details(unit: String, user: bool, tx: Sender<Msg>, wake: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let mut args = vec![];
        if user {
            args.push("--user".to_string());
        }
        let mut show = args.clone();
        show.extend(["show", &unit, "--no-pager", "-p", "UnitFileState,User,FragmentPath,ActiveEnterTimestamp,MainPID"]
            .iter()
            .map(|s| s.to_string()));
        let mut props = vec![];
        if let Ok(out) = Command::new("systemctl").args(&show).output() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some((k, v)) = line.split_once('=') {
                    props.push((k.to_string(), v.to_string()));
                }
            }
        }
        let mut j = args.clone();
        j.push(if user { "--user-unit".into() } else { "-u".into() });
        j.extend([unit.clone(), "-n".into(), "60".into(), "--no-pager".into(), "-o".into(), "short-iso".into()]);
        let log = match Command::new("journalctl").args(&j).output() {
            Ok(o) => {
                let mut t = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if t.is_empty() {
                    t = String::from_utf8_lossy(&o.stderr).trim().to_string();
                }
                if t.is_empty() || t == "-- No entries --" {
                    t = "No log entries you can see.".into();
                    if !user {
                        t.push_str(
                            "\nYour account may not be allowed to read system logs \
                             (it needs to be in the 'wheel' or 'systemd-journal' group).",
                        );
                    }
                }
                t
            }
            Err(e) => format!("Could not read the log: {e}"),
        };
        let _ = tx.send(Msg::ServiceDetails { unit, props, log });
        wake();
    });
}

pub const APP_ID: &str = "io.github.TaskCenter";
pub const APP_NAME: &str = "Task Center";

const ICON_SVG: &[u8] = include_bytes!("../data/io.github.TaskCenter.svg");
const ICON_PNG: &[u8] = include_bytes!("../data/icon-256.png");

fn data_home() -> Result<String, String> {
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    Ok(std::env::var("XDG_DATA_HOME").unwrap_or(format!("{home}/.local/share")))
}

/// Writes `bytes` to `path` unless it already holds exactly that. Returns whether it wrote.
fn write_if_changed(path: &str, bytes: &[u8]) -> Result<bool, String> {
    if std::fs::read(path).map(|old| old == bytes).unwrap_or(false) {
        return Ok(false);
    }
    if let Some(dir) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, bytes).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Puts the icon into the user's icon theme and writes the .desktop file.
/// On Wayland the window and taskbar icon come from the .desktop file whose name
/// matches the window's app id, so without these the desktop shows a generic icon.
/// Runs at every start and only touches files when something changed (e.g. the
/// program moved). Returns whether anything was written.
pub fn install_desktop_entry() -> Result<bool, String> {
    let exe = crate::update::program_path().ok_or("could not find the program's path")?;
    let exe = exe.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let data = data_home()?;
    let mut changed = false;
    changed |= write_if_changed(&format!("{data}/icons/hicolor/scalable/apps/{APP_ID}.svg"), ICON_SVG)?;
    changed |= write_if_changed(&format!("{data}/icons/hicolor/256x256/apps/{APP_ID}.png"), ICON_PNG)?;
    let text = format!(
        "[Desktop Entry]\nName={APP_NAME}\nGenericName=Task Manager\n\
         Comment=See and control what your computer is doing\nExec=\"{exe}\"\nIcon={APP_ID}\n\
         Terminal=false\nType=Application\nCategories=System;Monitor;\n\
         Keywords=task;manager;process;cpu;memory;gpu;monitor;service;\nStartupNotify=true\n\
         StartupWMClass={APP_ID}\n"
    );
    changed |= write_if_changed(&format!("{data}/applications/{APP_ID}.desktop"), text.as_bytes())?;
    if changed {
        // ask the desktop to re-read its app list now rather than at the next login
        for tool in ["kbuildsycoca6", "kbuildsycoca5"] {
            if crate::util::which(tool).is_some() {
                let _ = Command::new(tool).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
                break;
            }
        }
        if crate::util::which("update-desktop-database").is_some() {
            let _ = Command::new("update-desktop-database").arg(format!("{data}/applications")).status();
        }
        if crate::util::which("gtk-update-icon-cache").is_some() {
            let _ = Command::new("gtk-update-icon-cache").args(["-f", "-t", &format!("{data}/icons/hicolor")]).status();
        }
    }
    Ok(changed)
}
