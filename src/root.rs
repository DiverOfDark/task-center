//! Details of other users' processes that only root can read: disk use
//! (/proc/<pid>/io), the program file (/proc/<pid>/exe) and AMD/Intel graphics
//! use (/proc/<pid>/fdinfo). Turned on by the user ("Show all processes' details"):
//! a small shell script runs as root (through sudo or pkexec) and prints them
//! each time the sampler asks with a line on its input. Nothing else runs as
//! root: the script only reads /proc, and it ends when Task Center closes its
//! input (or exits).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

/// The script that runs as root. Reads a line ("drm" adds the graphics handles),
/// prints the files below, then a line with a single dot.
pub const SCRIPT: &str = "while read -r w; do
grep -sH -e ^read_bytes -e ^write_bytes /proc/[0-9]*/io
find /proc/[0-9]*/exe -maxdepth 0 -printf '%p %l\\n' 2>/dev/null
[ \"$w\" = drm ] && grep -sH ^drm- /dev/null $(find /proc/[0-9]*/fd -lname '/dev/dri/*' 2>/dev/null | sed s,/fd/,/fdinfo/,)
echo .
done";

/// The command for the password dialog and the launcher.
pub fn argv() -> Vec<String> {
    ["/bin/sh", "-c", SCRIPT].iter().map(|s| s.to_string()).collect()
}

/// What root read in one go.
#[derive(Default, Debug)]
pub struct Data {
    /// pid -> bytes read and written
    pub io: HashMap<i32, u64>,
    /// pid -> program file
    pub exe: HashMap<i32, String>,
    /// pid -> the fdinfo text of each /dev/dri handle (fd, its drm- lines)
    pub drm: HashMap<i32, Vec<(String, String)>>,
}

pub fn parse(out: &str) -> Data {
    let mut d = Data::default();
    let pid_of = |path: &str| path.strip_prefix("/proc/")?.split('/').next()?.parse::<i32>().ok();
    let mut drm: HashMap<(i32, String), String> = HashMap::new();
    for line in out.lines() {
        if let Some((path, rest)) = line.split_once(':')
            && let Some(pid) = pid_of(path)
        {
            if path.ends_with("/io") {
                let v = rest.split_once(':').map(|x| x.1).unwrap_or("").trim().parse::<u64>().unwrap_or(0);
                *d.io.entry(pid).or_default() += v;
                continue;
            }
            if let Some(fd) = path.rsplit_once("/fdinfo/").map(|x| x.1) {
                let t = drm.entry((pid, fd.to_string())).or_default();
                t.push_str(rest);
                t.push('\n');
                continue;
            }
        }
        if let Some((path, target)) = line.split_once(' ')
            && path.ends_with("/exe")
            && !target.is_empty()
            && let Some(pid) = pid_of(path)
        {
            d.exe.insert(pid, target.to_string());
        }
    }
    for ((pid, fd), text) in drm {
        d.drm.entry(pid).or_default().push((fd, text));
    }
    d
}

/// The running script: a thread talks to it, so a script that stops answering
/// only costs the sampler a timeout.
struct Reader {
    ask: Sender<bool>,
    answer: Receiver<Option<Data>>,
    child: Child,
}

static READER: Mutex<Option<Reader>> = Mutex::new(None);
/// READER is held while the script reads; the window asks this instead
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether root is reading the details now.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Stops the script (it ends when its input closes).
pub fn stop() {
    ACTIVE.store(false, Ordering::Relaxed);
    let r = READER.lock().unwrap().take();
    if let Some(r) = r {
        end(r);
    }
}

/// Closes the script's input (it ends on its own) and kills what we may (sudo,
/// not a pkexec'd shell); waits for it in the background.
fn end(r: Reader) {
    let Reader { ask, mut child, .. } = r;
    drop(ask);
    let _ = child.kill();
    std::thread::spawn(move || child.wait());
}

/// Starts the script behind `prefix` (`sudo -n --`, `pkexec --` or nothing when
/// already root) and checks that it answers.
pub fn start(prefix: &[&str]) -> Result<(), String> {
    stop();
    let mut a: Vec<String> = prefix.iter().map(|s| s.to_string()).collect();
    a.extend(argv());
    let mut child = Command::new(&a[0])
        .args(&a[1..])
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", a[0]))?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    // drained all along, so a chatty script never blocks on a full pipe; the last line explains a failure
    let last_err = std::sync::Arc::new(Mutex::new(String::new()));
    if let Some(err) = child.stderr.take() {
        let last = last_err.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    *last.lock().unwrap() = line.trim().to_string();
                }
            }
        });
    }
    let (ask, asked) = channel::<bool>();
    let (tell, answer) = channel();
    std::thread::Builder::new()
        .name("root-reader".into())
        .spawn(move || talk(stdin, BufReader::new(stdout), asked, tell))
        .map_err(|e| e.to_string())?;
    let mut r = Reader { ask, answer, child };
    // pkexec shows its password dialog first: wait for the user
    match ask_reader(&mut r, false, Duration::from_secs(120)) {
        Some(_) => {
            // the password is typed: errors from now on are the script's own, and not interesting
            *READER.lock().unwrap() = Some(r);
            ACTIVE.store(true, Ordering::Relaxed);
            Ok(())
        }
        None => {
            end(r);
            // the stderr thread catches up with the last words
            std::thread::sleep(Duration::from_millis(100));
            let line = last_err.lock().unwrap().clone();
            Err(if line.is_empty() { "it stopped".into() } else { line })
        }
    }
}

fn talk(mut stdin: ChildStdin, mut stdout: BufReader<std::process::ChildStdout>, asked: Receiver<bool>, tell: Sender<Option<Data>>) {
    while let Ok(drm) = asked.recv() {
        if stdin.write_all(if drm { b"drm\n" } else { b"-\n" }).and_then(|_| stdin.flush()).is_err() {
            let _ = tell.send(None);
            return;
        }
        let mut out = String::new();
        loop {
            let mut line = String::new();
            match stdout.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tell.send(None);
                    return;
                }
                Ok(_) if line == ".\n" => break,
                Ok(_) => out.push_str(&line),
            }
        }
        if tell.send(Some(parse(&out))).is_err() {
            return;
        }
    }
}

fn ask_reader(r: &mut Reader, drm: bool, wait: Duration) -> Option<Data> {
    // an answer left over from a request that timed out
    while r.answer.try_recv().is_ok() {}
    r.ask.send(drm).ok()?;
    r.answer.recv_timeout(wait).ok().flatten()
}

/// The details from root for this sample, when it's turned on. A script that
/// ended or hangs is stopped (the button then offers to start it again).
pub fn read(drm: bool) -> Option<Data> {
    let mut g = READER.lock().unwrap();
    let r = g.as_mut()?;
    let d = ask_reader(r, drm, Duration::from_secs(3));
    if d.is_none() {
        ACTIVE.store(false, Ordering::Relaxed);
        end(g.take().unwrap());
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_script_output() {
        let out = "/proc/12/io:read_bytes: 4096\n/proc/12/io:write_bytes: 100\n\
                   /proc/1/exe /usr/lib/systemd/systemd\n/proc/2/exe \n\
                   /proc/30/exe /opt/my app/bin (deleted)\n\
                   /proc/40/fdinfo/7:drm-pdev:\t0000:74:00.0\n/proc/40/fdinfo/7:drm-client-id:\t5\n";
        let d = parse(out);
        assert_eq!(d.io[&12], 4196);
        assert_eq!(d.exe[&1], "/usr/lib/systemd/systemd");
        assert!(!d.exe.contains_key(&2));
        assert_eq!(d.exe[&30], "/opt/my app/bin (deleted)");
        assert_eq!(d.drm[&40], vec![("7".to_string(), "drm-pdev:\t0000:74:00.0\ndrm-client-id:\t5\n".to_string())]);
    }

    #[test]
    fn script_runs_as_a_normal_user() {
        // without root it still answers (for the processes it can read)
        start(&[]).unwrap();
        let d = read(true).unwrap();
        assert!(d.io.contains_key(&(std::process::id() as i32)));
        assert!(d.exe.contains_key(&(std::process::id() as i32)));
        stop();
        assert!(!active());
    }
}
