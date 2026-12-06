//! Keeps Task Center's own memory in RAM.
//!
//! A task manager is needed most when the computer is short of memory, and
//! that is when the kernel moves the pages of a program that sits idle between
//! samples to swap, and drops its code (which an AppImage reads back through
//! its FUSE mount, whose helper is itself swapped out). Every frame then waits
//! for thousands of pages to come back from a disk that is already the
//! bottleneck, and the window freezes for minutes.
//!
//! So the program's own code is read in and locked, and every other mapping
//! is locked as it is used (MLOCK_ONFAULT: only pages actually touched take
//! RAM, about the size the program has anyway). New mappings (a grown heap, a
//! big buffer) are picked up on the next round.

use std::collections::HashSet;
use std::fs;
use std::time::Duration;

/// How much address space may be locked at most (the kernel counts mapped
/// size, not what is in RAM, against RLIMIT_MEMLOCK).
const CAP: u64 = 1 << 30;

/// The graphics drivers' shader compilers: only used while the window starts,
/// yet tens of MB of them stay in RAM (other programs use them too, so they
/// can't be let go of first).
const SKIP: [&str; 2] = ["/libLLVM", "/libnvidia-gpucomp"];

struct Mapping {
    start: usize,
    end: usize,
    path: String,
}

impl Mapping {
    fn len(&self) -> u64 {
        (self.end - self.start) as u64
    }
}

/// The mappings worth locking: readable or writable ones, not device memory
/// (graphics card buffers) and not reserved holes (---p).
fn mappings() -> Vec<Mapping> {
    let text = fs::read_to_string("/proc/self/maps").unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let (range, perms) = (it.next()?, it.next()?);
            let path = it.nth(3).unwrap_or("").to_string();
            if perms.starts_with("---") || path.starts_with("/dev/") || SKIP.iter().any(|s| path.contains(s)) || matches!(path.as_str(), "[vvar]" | "[vvar_vclock]" | "[vsyscall]") {
                return None;
            }
            let (a, b) = range.split_once('-')?;
            Some(Mapping { start: usize::from_str_radix(a, 16).ok()?, end: usize::from_str_radix(b, 16).ok()?, path })
        })
        .collect()
}

/// How much is locked now (VmLck), in bytes.
fn locked() -> u64 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("VmLck:")?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()))
        .unwrap_or(0)
        * 1024
}

/// The most that may be locked: the soft limit, raised to the hard one where allowed.
fn budget() -> u64 {
    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    unsafe {
        if libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut lim) != 0 {
            return 0;
        }
        if lim.rlim_cur < lim.rlim_max {
            let raised = libc::rlimit { rlim_cur: lim.rlim_max, rlim_max: lim.rlim_max };
            if libc::setrlimit(libc::RLIMIT_MEMLOCK, &raised) == 0 {
                lim = raised;
            }
        }
    }
    lim.rlim_cur.min(CAP)
}

/// One round: locks the mappings not locked before, the program's own code
/// first (read in whole), then data, then libraries, smallest first, while the
/// limit allows. `done` holds the mappings locked so far.
fn round(exe: &str, done: &mut HashSet<(usize, usize)>, budget: u64) {
    let all = mappings();
    // forget mappings that are gone, so a new one at the same place is locked again
    let live: HashSet<(usize, usize)> = all.iter().map(|m| (m.start, m.end)).collect();
    done.retain(|k| live.contains(k));
    let mut todo: Vec<&Mapping> = all.iter().filter(|m| !done.contains(&(m.start, m.end))).collect();
    let rank = |m: &Mapping| {
        if m.path == exe {
            0
        } else if m.path.is_empty() || m.path.starts_with('[') {
            1
        } else {
            2
        }
    };
    todo.sort_by_key(|m| (rank(m), m.len()));
    let mut used = locked();
    for m in todo {
        if used + m.len() > budget {
            continue;
        }
        let ptr = m.start as *const libc::c_void;
        let len = m.end - m.start;
        let ok = unsafe {
            if m.path == exe {
                // read the code in now: later it would come through the FUSE mount
                libc::mlock(ptr, len) == 0 || libc::mlock2(ptr, len, libc::MLOCK_ONFAULT as _) == 0
            } else {
                libc::mlock2(ptr, len, libc::MLOCK_ONFAULT as _) == 0
            }
        };
        if ok {
            used += m.len();
            done.insert((m.start, m.end));
        }
    }
}

/// Starts the thread that keeps the program's memory in RAM.
/// TASK_CENTER_NO_PIN=1 turns it off.
pub fn start() {
    if std::env::var_os("TASK_CENTER_NO_PIN").is_some() {
        return;
    }
    let exe = fs::read_link("/proc/self/exe").map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let _ = std::thread::Builder::new().name("keep-in-ram".into()).spawn(move || {
        let budget = budget();
        if budget == 0 {
            return;
        }
        let mut done = HashSet::new();
        loop {
            round(&exe, &mut done, budget);
            std::thread::sleep(Duration::from_secs(10));
        }
    });
}
