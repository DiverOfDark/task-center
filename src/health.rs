//! Drive health from SMART. Normally from the UDisks2 service: it reads the
//! drives as root and shares the results over D-Bus, so no password is needed,
//! and it uses its cached data, so a sleeping hard disk isn't woken. Without
//! UDisks, `smartctl` (run as root, on request) gives the same picture.

use std::collections::HashMap;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const DEST: &str = "org.freedesktop.UDisks2";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Good,
    Warning,
    Failing,
}

#[derive(Clone, Debug)]
pub struct DiskHealth {
    pub level: Level,
    /// what is wrong, worst first; empty when the drive is fine
    pub problems: Vec<(Level, String)>,
    /// (label, value) facts from SMART: power-on time, wear, errors, …
    pub facts: Vec<(String, String)>,
    /// "UDisks" or "smartctl"
    pub source: &'static str,
    /// the drive's temperature as SMART reports it, in °C
    pub temp: Option<f64>,
}

impl DiskHealth {
    fn new(source: &'static str) -> Self {
        DiskHealth { level: Level::Good, problems: vec![], facts: vec![], source, temp: None }
    }
    pub fn label(&self) -> &'static str {
        match self.level {
            Level::Good => "Healthy",
            Level::Warning => "Warning",
            Level::Failing => "Failing",
        }
    }
    /// "Healthy", or "Warning: 8 bad sectors"
    pub fn summary(&self) -> String {
        match self.problems.first() {
            Some((_, p)) => format!("{}: {p}", self.label()),
            None => self.label().into(),
        }
    }
    fn raise(&mut self, level: Level, problem: String) {
        self.level = self.level.max(level);
        self.problems.push((level, problem));
        // worst first (the sort is stable, so equal ones keep their order)
        self.problems.sort_by_key(|p| std::cmp::Reverse(p.0));
    }
    fn fact(&mut self, label: &str, value: Option<String>) {
        if let Some(v) = value {
            self.facts.push((label.into(), v));
        }
    }
}

/// The health of every disk, and whether UDisks could be asked at all.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// false when there's no UDisks2 service (or no system D-Bus)
    pub udisks: bool,
    /// by kernel name (sda, nvme0n1); disks without SMART are left out
    pub disks: HashMap<String, DiskHealth>,
}

// ------------------------------------------------------------ the rules

/// What SMART says about an NVMe drive, wherever it came from.
#[derive(Default)]
struct Nvme {
    /// "spare", "temperature", "degraded", "readonly", "volatile_mem", "pmr_readonly"
    critical: Vec<String>,
    power_on_hours: Option<u64>,
    percent_used: Option<u64>,
    avail_spare: Option<u64>,
    spare_thresh: Option<u64>,
    media_errors: Option<u64>,
    unsafe_shutdowns: Option<u64>,
    power_cycles: Option<u64>,
    selftest: Option<String>,
}

/// What SMART says about a SATA/ATA drive, wherever it came from.
#[derive(Default)]
struct Ata {
    /// the drive's own overall verdict
    failing: bool,
    /// attributes below their threshold now / at some time in the past
    attrs_failing: u64,
    attrs_failed_past: u64,
    power_on_hours: Option<u64>,
    reallocated: Option<u64>,
    pending: Option<u64>,
    uncorrectable: Option<u64>,
    /// UDisks' own count of bad sectors
    bad_sectors: u64,
    crc_errors: Option<u64>,
    power_cycles: Option<u64>,
    selftest: Option<String>,
}

fn hours(h: u64) -> String {
    let days = h / 24;
    if days >= 365 {
        format!("{:.1} years ({h} h)", days as f64 / 365.0)
    } else if days > 0 {
        format!("{days} days ({h} h)")
    } else {
        format!("{h} hours")
    }
}

/// SMART reports Kelvin; 0 means unknown
fn kelvin(k: f64) -> Option<f64> {
    (k > 200.0).then_some(k - 273.15)
}

fn nvme_health(d: Nvme, source: &'static str) -> DiskHealth {
    let mut h = DiskHealth::new(source);
    for w in &d.critical {
        let (level, text) = match w.as_str() {
            "spare" => (Level::Failing, "spare space is used up"),
            "temperature" => (Level::Warning, "it is too hot"),
            "degraded" => (Level::Failing, "the drive reports degraded reliability"),
            "readonly" => (Level::Failing, "the drive switched to read-only"),
            "volatile_mem" => (Level::Warning, "its backup power for the cache failed"),
            "pmr_readonly" => (Level::Warning, "its persistent memory is read-only"),
            _ => (Level::Warning, "the drive reports a critical warning"),
        };
        h.raise(level, text.into());
    }
    h.fact("Powered on", d.power_on_hours.map(hours));
    if let Some(used) = d.percent_used {
        h.fact("Rated life used", Some(format!("{used}%")));
        if used >= 100 {
            h.raise(Level::Warning, format!("past its rated life ({used}% used)"));
        } else if used >= 90 {
            h.raise(Level::Warning, format!("{used}% of its rated life used"));
        }
    }
    if let (Some(spare), Some(thresh)) = (d.avail_spare, d.spare_thresh) {
        h.fact("Spare space left", Some(format!("{spare}% (limit {thresh}%)")));
        if spare <= thresh && !d.critical.iter().any(|w| w == "spare") {
            h.raise(Level::Failing, "spare space is used up".into());
        }
    }
    if let Some(n) = d.media_errors {
        h.fact("Media errors", Some(n.to_string()));
        if n > 0 {
            h.raise(Level::Warning, format!("{n} media errors"));
        }
    }
    h.fact("Unsafe shutdowns", d.unsafe_shutdowns.map(|n| n.to_string()));
    h.fact("Power cycles", d.power_cycles.map(|n| n.to_string()));
    if let Some(s) = d.selftest {
        selftest(&mut h, &s);
    }
    h
}

fn ata_health(d: Ata, source: &'static str) -> DiskHealth {
    let mut h = DiskHealth::new(source);
    if d.failing {
        h.raise(Level::Failing, "the drive predicts it will fail soon".into());
    }
    if d.attrs_failing > 0 {
        h.raise(Level::Failing, format!("{} SMART values are below the safe limit", d.attrs_failing));
    }
    h.fact("Powered on", d.power_on_hours.filter(|h| *h > 0).map(hours));
    h.fact("Reallocated sectors", d.reallocated.map(|n| n.to_string()));
    h.fact("Pending sectors", d.pending.map(|n| n.to_string()));
    h.fact("Uncorrectable sectors", d.uncorrectable.map(|n| n.to_string()));
    let bad = d
        .bad_sectors
        .max(d.reallocated.unwrap_or(0) + d.pending.unwrap_or(0))
        .max(d.uncorrectable.unwrap_or(0));
    if bad > 0 {
        h.raise(Level::Warning, format!("{bad} bad sectors"));
    }
    h.fact("Cable (CRC) errors", d.crc_errors.filter(|n| *n > 0).map(|n| n.to_string()));
    h.fact("Power cycles", d.power_cycles.map(|n| n.to_string()));
    if d.attrs_failed_past > 0 {
        h.fact("Values that failed before", Some(d.attrs_failed_past.to_string()));
    }
    if let Some(s) = d.selftest {
        selftest(&mut h, &s);
    }
    h
}

/// `status` as UDisks names it: success, aborted, interrupted, inprogress, fatal, error_*
fn selftest(h: &mut DiskHealth, status: &str) {
    let text = match status {
        "success" | "" => return,
        "inprogress" => "running",
        "aborted" | "interrupted" => "stopped",
        _ => {
            h.raise(Level::Warning, "the last self-test failed".into());
            "failed"
        }
    };
    h.facts.push(("Last self-test".into(), text.into()));
}

// ------------------------------------------------------------ UDisks

/// Asks UDisks about every disk (kernel names: sda, nvme0n1).
pub fn read_all(disks: &[String]) -> Report {
    let mut out = Report::default();
    let Ok(conn) = Connection::system() else { return out };
    // running, or startable on demand
    let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(&conn) else { return out };
    let name = zbus::names::BusName::try_from(DEST).expect("valid bus name");
    let running = dbus.name_has_owner(name.clone()).unwrap_or(false);
    let startable = || dbus.list_activatable_names().map(|n| n.iter().any(|x| x.as_str() == DEST)).unwrap_or(false);
    if !running && !startable() {
        return out;
    }
    out.udisks = true;
    for name in disks {
        if let Some(h) = read_one(&conn, name) {
            out.disks.insert(name.clone(), h);
        }
    }
    out
}

fn prop<T>(conn: &Connection, path: &str, iface: &str, name: &str) -> Option<T>
where
    T: TryFrom<OwnedValue>,
    T::Error: Into<zbus::Error>,
{
    let p = Proxy::new(conn, DEST, path, iface).ok()?;
    p.get_property::<T>(name).ok()
}

fn read_one(conn: &Connection, name: &str) -> Option<DiskHealth> {
    let block = format!("/org/freedesktop/UDisks2/block_devices/{name}");
    let drive: OwnedObjectPath = prop(conn, &block, "org.freedesktop.UDisks2.Block", "Drive")?;
    let drive = drive.as_str().to_string();
    if drive == "/" {
        return None;
    }
    if prop::<u64>(conn, &drive, "org.freedesktop.UDisks2.NVMe.Controller", "SmartUpdated").is_some_and(|t| t > 0) {
        let mut h = nvme_health(udisks_nvme(conn, &drive), "UDisks");
        h.temp = prop::<u16>(conn, &drive, "org.freedesktop.UDisks2.NVMe.Controller", "SmartTemperature").and_then(|k| kelvin(k as f64));
        return Some(h);
    }
    let mut h = udisks_ata(conn, &drive).map(|d| ata_health(d, "UDisks"))?;
    h.temp = prop::<f64>(conn, &drive, "org.freedesktop.UDisks2.Drive.Ata", "SmartTemperature").and_then(kelvin);
    Some(h)
}

fn udisks_nvme(conn: &Connection, drive: &str) -> Nvme {
    const IFACE: &str = "org.freedesktop.UDisks2.NVMe.Controller";
    let attrs: HashMap<String, OwnedValue> = Proxy::new(conn, DEST, drive, IFACE)
        .ok()
        .and_then(|p| p.call("SmartGetAttributes", &(HashMap::<String, OwnedValue>::new(),)).ok())
        .unwrap_or_default();
    let num = |k: &str| -> Option<u64> {
        let v = attrs.get(k)?;
        u8::try_from(v).map(u64::from).ok().or_else(|| u64::try_from(v).ok()).or_else(|| u16::try_from(v).map(u64::from).ok())
    };
    Nvme {
        critical: prop(conn, drive, IFACE, "SmartCriticalWarning").unwrap_or_default(),
        power_on_hours: prop(conn, drive, IFACE, "SmartPowerOnHours"),
        percent_used: num("percent_used"),
        avail_spare: num("avail_spare"),
        spare_thresh: num("spare_thresh"),
        media_errors: num("media_errors"),
        unsafe_shutdowns: num("unsafe_shutdowns"),
        power_cycles: num("power_cycles"),
        selftest: prop(conn, drive, IFACE, "SmartSelftestStatus"),
    }
}

fn udisks_ata(conn: &Connection, drive: &str) -> Option<Ata> {
    const IFACE: &str = "org.freedesktop.UDisks2.Drive.Ata";
    if !prop::<bool>(conn, drive, IFACE, "SmartSupported")? || !prop::<bool>(conn, drive, IFACE, "SmartEnabled").unwrap_or(false) {
        return None;
    }
    if prop::<u64>(conn, drive, IFACE, "SmartUpdated").unwrap_or(0) == 0 {
        return None; // not read yet
    }
    // (id, name, flags, value, worst, threshold, pretty, pretty unit, expansion)
    type Attr = (u8, String, u16, i32, i32, i32, i64, i32, HashMap<String, OwnedValue>);
    let attrs: Vec<Attr> = Proxy::new(conn, DEST, drive, IFACE)
        .ok()
        .and_then(|p| p.call("SmartGetAttributes", &(HashMap::<String, OwnedValue>::new(),)).ok())
        .unwrap_or_default();
    let raw = |id: u8| attrs.iter().find(|a| a.0 == id).map(|a| a.6.max(0) as u64);
    let count = |name: &str| prop::<i32>(conn, drive, IFACE, name).unwrap_or(0).max(0) as u64;
    Some(Ata {
        failing: prop::<bool>(conn, drive, IFACE, "SmartFailing").unwrap_or(false),
        attrs_failing: count("SmartNumAttributesFailing"),
        attrs_failed_past: count("SmartNumAttributesFailedInThePast"),
        power_on_hours: prop::<u64>(conn, drive, IFACE, "SmartPowerOnSeconds").map(|s| s / 3600),
        reallocated: raw(5),
        pending: raw(197),
        uncorrectable: raw(198),
        bad_sectors: prop::<i64>(conn, drive, IFACE, "SmartNumBadSectors").unwrap_or(0).max(0) as u64,
        crc_errors: raw(199),
        power_cycles: raw(12),
        selftest: prop(conn, drive, IFACE, "SmartSelftestStatus"),
    })
}

// ------------------------------------------------------------ smartctl

/// The arguments for `smartctl` (run as root) to read one disk.
pub fn smartctl_argv(disk: &str) -> Vec<String> {
    // a full path: pkexec doesn't look in /usr/sbin
    let smartctl = crate::util::which("smartctl").unwrap_or_else(|| "smartctl".into());
    [smartctl.as_str(), "--json=c", "-a", &format!("/dev/{disk}")].iter().map(|s| s.to_string()).collect()
}

/// Health from the output of `smartctl --json -a`; None when it has no SMART data.
pub fn from_smartctl(json: &str) -> Option<DiskHealth> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let mut h = from_smartctl_value(&v)?;
    h.temp = v["temperature"]["current"].as_f64().filter(|t| *t > 0.0);
    Some(h)
}

fn from_smartctl_value(v: &serde_json::Value) -> Option<DiskHealth> {
    let n = |x: &serde_json::Value| x.as_u64();
    if let Some(log) = v.get("nvme_smart_health_information_log") {
        let bits = log["critical_warning"].as_u64().unwrap_or(0);
        let names = ["spare", "temperature", "degraded", "readonly", "volatile_mem", "pmr_readonly"];
        let critical = names.iter().enumerate().filter(|(i, _)| bits & (1 << i) != 0).map(|(_, s)| s.to_string()).collect();
        return Some(nvme_health(
            Nvme {
                critical,
                power_on_hours: n(&log["power_on_hours"]),
                percent_used: n(&log["percentage_used"]),
                avail_spare: n(&log["available_spare"]),
                spare_thresh: n(&log["available_spare_threshold"]),
                media_errors: n(&log["media_errors"]),
                unsafe_shutdowns: n(&log["unsafe_shutdowns"]),
                power_cycles: n(&log["power_cycles"]),
                selftest: None,
            },
            "smartctl",
        ));
    }
    let table = v["ata_smart_attributes"]["table"].as_array();
    let passed = v["smart_status"]["passed"].as_bool();
    if table.is_none() && passed.is_none() {
        return None;
    }
    let table = table.cloned().unwrap_or_default();
    let raw = |id: u64| table.iter().find(|a| a["id"].as_u64() == Some(id)).and_then(|a| a["raw"]["value"].as_u64());
    let failed = |when: &[&str]| table.iter().filter(|a| when.contains(&a["when_failed"].as_str().unwrap_or(""))).count() as u64;
    Some(ata_health(
        Ata {
            failing: passed == Some(false),
            attrs_failing: failed(&["now"]),
            attrs_failed_past: failed(&["past", "in_the_past"]),
            power_on_hours: n(&v["power_on_time"]["hours"]),
            reallocated: raw(5),
            pending: raw(197),
            uncorrectable: raw(198),
            bad_sectors: 0,
            crc_errors: raw(199),
            power_cycles: n(&v["power_cycle_count"]).or_else(|| raw(12)),
            selftest: None,
        },
        "smartctl",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smartctl_nvme() {
        let j = r#"{"temperature":{"current":41},"nvme_smart_health_information_log":{"critical_warning":4,"available_spare":100,
            "available_spare_threshold":10,"percentage_used":7,"power_on_hours":9834,"media_errors":0,
            "unsafe_shutdowns":18,"power_cycles":620}}"#;
        let h = from_smartctl(j).unwrap();
        assert_eq!(h.level, Level::Failing);
        assert_eq!(h.summary(), "Failing: the drive reports degraded reliability");
        assert!(h.facts.iter().any(|f| f.0 == "Rated life used" && f.1 == "7%"));
        assert!(h.facts.iter().any(|f| f.0 == "Powered on" && f.1 == "1.1 years (9834 h)"));
        assert_eq!(h.temp, Some(41.0));
    }

    #[test]
    fn smartctl_ata() {
        let j = r#"{"smart_status":{"passed":true},"power_on_time":{"hours":100},"power_cycle_count":5,
            "ata_smart_attributes":{"table":[{"id":5,"when_failed":"","raw":{"value":8}},
            {"id":197,"when_failed":"","raw":{"value":0}}]}}"#;
        let h = from_smartctl(j).unwrap();
        assert_eq!(h.summary(), "Warning: 8 bad sectors");
        let ok = r#"{"smart_status":{"passed":true},"ata_smart_attributes":{"table":[]}}"#;
        assert_eq!(from_smartctl(ok).unwrap().level, Level::Good);
        let failing = r#"{"smart_status":{"passed":false}}"#;
        assert_eq!(from_smartctl(failing).unwrap().level, Level::Failing);
        assert!(from_smartctl(r#"{"device":{"name":"/dev/sdx"}}"#).is_none());
    }
}
