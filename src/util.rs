//! Number formatting and small file helpers shared by every tab.

use std::fs;
use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunError {
    /// the program isn't there or couldn't be started
    Spawn,
    /// it didn't finish in time and was stopped
    Timeout,
}

/// Runs a command and returns what it printed. A command that takes longer than
/// `timeout` is killed: a hung nvidia-smi or podman must not hold up its reader forever.
pub fn run_timeout(cmd: &mut Command, timeout: Duration) -> Result<Output, RunError> {
    let deadline = Instant::now() + timeout;
    let mut child =
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|_| RunError::Spawn)?;
    let Some(mut pipe) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(RunError::Spawn);
    };
    // read on a thread: a command that prints more than the pipe holds would never end otherwise
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = vec![];
        let _ = pipe.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let stdout = rx.recv_timeout(timeout).ok();
    // the output ended, so the command is done or about to be
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if stdout.is_some() && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            _ => break None,
        }
    };
    match (stdout, status) {
        (Some(stdout), Some(status)) => Ok(Output { status, stdout, stderr: vec![] }),
        _ => {
            // waiting for the killed command keeps stuck copies from piling up
            let _ = child.kill();
            let _ = child.wait();
            Err(RunError::Timeout)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn run_timeout() {
        use std::process::Command;
        use std::time::{Duration, Instant};
        let out = super::run_timeout(Command::new("sh").args(["-c", "head -c 300000 /dev/zero"]), Duration::from_secs(5));
        assert_eq!(out.map(|o| o.stdout.len()), Ok(300000));
        let t0 = Instant::now();
        let out = super::run_timeout(Command::new("sleep").arg("30"), Duration::from_millis(200));
        assert_eq!(out.map(|o| o.stdout.len()), Err(super::RunError::Timeout));
        assert!(t0.elapsed() < Duration::from_secs(2));
        let out = super::run_timeout(&mut Command::new("/does/not/exist"), Duration::from_secs(1));
        assert_eq!(out.map(|o| o.stdout.len()), Err(super::RunError::Spawn));
    }

    #[test]
    fn unescape() {
        assert_eq!(super::unescape_unit("app-org.foo\\x2dbar"), "app-org.foo-bar");
        assert_eq!(super::unescape_unit("Donn\\xc3\\xa9es"), "Données");
        assert_eq!(super::unescape_unit("Données\\x"), "Données\\x");
        assert_eq!(super::unescape_unit("a\\xé1"), "a\\xé1");
    }
}
