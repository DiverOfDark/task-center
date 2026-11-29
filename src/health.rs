//! Drive health from SMART, as the UDisks2 service reports it. UDisks reads the
//! drives as root and shares the results over D-Bus, so no password is needed,
//! and it uses its cached data, so a sleeping hard disk isn't woken.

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
}

impl DiskHealth {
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
}

/// Health of each disk by kernel name (sda, nvme0n1). Disks UDisks doesn't know,
/// or without SMART, are left out.
pub fn read_all(disks: &[String]) -> HashMap<String, DiskHealth> {
    let mut out = HashMap::new();
    let Ok(conn) = Connection::system() else { return out };
    for name in disks {
        if let Some(h) = read_one(&conn, name) {
            out.insert(name.clone(), h);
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
        return nvme(conn, &drive);
    }
    ata(conn, &drive)
}

fn hours(h: u64) -> String {
    let days = h / 24;
    if days >= 365 {
        format!("{h} hours ({:.1} years)", days as f64 / 365.0)
    } else if days > 0 {
        format!("{h} hours ({days} days)")
    } else {
        format!("{h} hours")
    }
}

fn nvme(conn: &Connection, drive: &str) -> Option<DiskHealth> {
    const IFACE: &str = "org.freedesktop.UDisks2.NVMe.Controller";
    let mut h = DiskHealth { level: Level::Good, problems: vec![], facts: vec![] };
    let warnings: Vec<String> = prop(conn, drive, IFACE, "SmartCriticalWarning").unwrap_or_default();
    for w in &warnings {
        let (level, text) = match w.as_str() {
            "spare" => (Level::Failing, "spare space is used up"),
            "temperature" => (Level::Warning, "it is too hot"),
            "degraded" => (Level::Failing, "the drive reports degraded reliability"),
            "readonly" => (Level::Failing, "the drive switched to read-only"),
            "volatile_mem" => (Level::Warning, "its backup power for the cache failed"),
            "pmr_readonly" => (Level::Warning, "its persistent memory is read-only"),
            _ => (Level::Warning, "the drive reports a critical warning"),
        };
        h.raise(level, text.to_string());
    }
    if let Some(hrs) = prop::<u64>(conn, drive, IFACE, "SmartPowerOnHours") {
        h.facts.push(("Powered on".into(), hours(hrs)));
    }
    let attrs: HashMap<String, OwnedValue> = Proxy::new(conn, DEST, drive, IFACE)
        .ok()
        .and_then(|p| p.call("SmartGetAttributes", &(HashMap::<String, OwnedValue>::new(),)).ok())
        .unwrap_or_default();
    let num = |k: &str| -> Option<u64> {
        let v = attrs.get(k)?;
        u8::try_from(v).map(u64::from).ok().or_else(|| u64::try_from(v).ok()).or_else(|| u16::try_from(v).map(u64::from).ok())
    };
    if let Some(used) = num("percent_used") {
        h.facts.push(("Rated life used".into(), format!("{used}%")));
        if used >= 100 {
            h.raise(Level::Warning, format!("past its rated life ({used}% used)"));
        } else if used >= 90 {
            h.raise(Level::Warning, format!("{used}% of its rated life used"));
        }
    }
    if let (Some(spare), Some(thresh)) = (num("avail_spare"), num("spare_thresh")) {
        h.facts.push(("Spare space left".into(), format!("{spare}% (limit {thresh}%)")));
        if spare <= thresh && !warnings.iter().any(|w| w == "spare") {
            h.raise(Level::Failing, "spare space is used up".into());
        }
    }
    if let Some(n) = num("media_errors") {
        h.facts.push(("Media errors".into(), n.to_string()));
        if n > 0 {
            h.raise(Level::Warning, format!("{n} media errors"));
        }
    }
    if let Some(n) = num("unsafe_shutdowns") {
        h.facts.push(("Unsafe shutdowns".into(), n.to_string()));
    }
    if let Some(n) = num("power_cycles") {
        h.facts.push(("Power cycles".into(), n.to_string()));
    }
    if let Some(s) = prop::<String>(conn, drive, IFACE, "SmartSelftestStatus") {
        selftest(&mut h, &s);
    }
    Some(h)
}

fn ata(conn: &Connection, drive: &str) -> Option<DiskHealth> {
    const IFACE: &str = "org.freedesktop.UDisks2.Drive.Ata";
    if !prop::<bool>(conn, drive, IFACE, "SmartSupported")? || !prop::<bool>(conn, drive, IFACE, "SmartEnabled").unwrap_or(false) {
        return None;
    }
    if prop::<u64>(conn, drive, IFACE, "SmartUpdated").unwrap_or(0) == 0 {
        return None; // not read yet
    }
    let mut h = DiskHealth { level: Level::Good, problems: vec![], facts: vec![] };
    if prop::<bool>(conn, drive, IFACE, "SmartFailing").unwrap_or(false) {
        h.raise(Level::Failing, "the drive predicts it will fail soon".into());
    }
    let failing: i32 = prop(conn, drive, IFACE, "SmartNumAttributesFailing").unwrap_or(0);
    if failing > 0 {
        h.raise(Level::Failing, format!("{failing} SMART values are below the safe limit"));
    }
    if let Some(secs) = prop::<u64>(conn, drive, IFACE, "SmartPowerOnSeconds").filter(|s| *s > 0) {
        h.facts.push(("Powered on".into(), hours(secs / 3600)));
    }
    // (id, name, flags, value, worst, threshold, pretty, pretty unit, expansion)
    type Attr = (u8, String, u16, i32, i32, i32, i64, i32, HashMap<String, OwnedValue>);
    let attrs: Vec<Attr> = Proxy::new(conn, DEST, drive, IFACE)
        .ok()
        .and_then(|p| p.call("SmartGetAttributes", &(HashMap::<String, OwnedValue>::new(),)).ok())
        .unwrap_or_default();
    let raw = |id: u8| attrs.iter().find(|a| a.0 == id).map(|a| a.6.max(0) as u64);
    let reallocated = raw(5);
    let pending = raw(197);
    let uncorrectable = raw(198);
    if let Some(n) = reallocated {
        h.facts.push(("Reallocated sectors".into(), n.to_string()));
    }
    if let Some(n) = pending {
        h.facts.push(("Pending sectors".into(), n.to_string()));
    }
    if let Some(n) = uncorrectable {
        h.facts.push(("Uncorrectable sectors".into(), n.to_string()));
    }
    let bad = prop::<i64>(conn, drive, IFACE, "SmartNumBadSectors").unwrap_or(0).max(0) as u64;
    let bad = bad.max(reallocated.unwrap_or(0) + pending.unwrap_or(0)).max(uncorrectable.unwrap_or(0));
    if bad > 0 {
        h.raise(Level::Warning, format!("{bad} bad sectors"));
    }
    if let Some(n) = raw(199).filter(|n| *n > 0) {
        h.facts.push(("Cable (CRC) errors".into(), n.to_string()));
    }
    if let Some(n) = raw(12) {
        h.facts.push(("Power cycles".into(), n.to_string()));
    }
    let past: i32 = prop(conn, drive, IFACE, "SmartNumAttributesFailedInThePast").unwrap_or(0);
    if past > 0 {
        h.facts.push(("Values that failed before".into(), past.to_string()));
    }
    if let Some(s) = prop::<String>(conn, drive, IFACE, "SmartSelftestStatus") {
        selftest(&mut h, &s);
    }
    Some(h)
}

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
