//! Number formatting and small file helpers shared by every tab.

use std::fs;

pub fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn read_u64(path: &str) -> Option<u64> {
    read(path)?.parse().ok()
}

pub fn read_i64(path: &str) -> Option<i64> {
    read(path)?.parse().ok()
}

pub fn fmt_bytes(n: f64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n;
    let mut i = 0;
    while v.abs() >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        return format!("{} B", v as i64);
    }
    let digits = if v < 10.0 { 2 } else if v < 100.0 { 1 } else { 0 };
    format!("{:.*} {}", digits, v, units[i])
}

pub fn fmt_rate(n: f64) -> String {
    format!("{}/s", fmt_bytes(n))
}

pub fn fmt_bits(bytes_per_sec: f64) -> String {
    let units = ["bps", "Kbps", "Mbps", "Gbps", "Tbps"];
    let mut v = bytes_per_sec * 8.0;
    let mut i = 0;
    while v >= 1000.0 && i < units.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        return format!("{} {}", v as i64, units[i]);
    }
    let digits = if v < 10.0 { 2 } else if v < 100.0 { 1 } else { 0 };
    format!("{:.*} {}", digits, v, units[i])
}

pub fn fmt_pct(p: f64) -> String {
    format!("{:.0}%", p)
}

pub fn fmt_freq(mhz: Option<f64>) -> String {
    match mhz {
        Some(m) if m > 0.0 => {
            if m >= 1000.0 { format!("{:.2} GHz", m / 1000.0) } else { format!("{:.0} MHz", m) }
        }
        _ => "–".into(),
    }
}

pub fn fmt_duration(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let (d, rem) = (s / 86400, s % 86400);
    let (h, rem) = (rem / 3600, rem % 3600);
    let (m, s) = (rem / 60, rem % 60);
    if d > 0 { format!("{d}:{h:02}:{m:02}:{s:02}") } else { format!("{h:02}:{m:02}:{s:02}") }
}

/// systemd and udev escape bytes as "\\xNN" ('-' is "\\x2d"); the result is UTF-8.
pub fn unescape_unit(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1] == b'x' {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 2]), hex(bytes[i + 3])) {
                out.push((h * 16 + l) as u8);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A program's path: from PATH, then the sbin folders (Debian and Ubuntu leave
/// those out of a normal user's PATH, but smartctl and dmidecode live there).
pub fn which(program: &str) -> Option<String> {
    let path = std::env::var("PATH").unwrap_or_default();
    for dir in path.split(':').chain(["/usr/local/sbin", "/usr/sbin", "/sbin"]) {
        let p = format!("{dir}/{program}");
        if fs::metadata(&p).map(|m| m.is_file()).unwrap_or(false) {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn unescape() {
        assert_eq!(super::unescape_unit("app-org.foo\\x2dbar"), "app-org.foo-bar");
        assert_eq!(super::unescape_unit("Donn\\xc3\\xa9es"), "Données");
        assert_eq!(super::unescape_unit("Données\\x"), "Données\\x");
        assert_eq!(super::unescape_unit("a\\xé1"), "a\\xé1");
    }
}
