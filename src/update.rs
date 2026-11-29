//! Updates from GitHub releases. The AppImage replaces itself with the new
//! release's AppImage; other builds only point to the download page.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

use crate::actions::Msg;

pub const REPO: &str = "DiverOfDark/task-center";
pub const RELEASES_PAGE: &str = "https://github.com/DiverOfDark/task-center/releases/latest";
pub const HOME_PAGE: &str = "https://github.com/DiverOfDark/task-center";
pub const ISSUES_PAGE: &str = "https://github.com/DiverOfDark/task-center/issues";

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub page: String,
    /// the AppImage for this processor, when the release has one
    pub asset: Option<Asset>,
}

#[derive(Clone, Debug)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// "sha256:<hex>", as GitHub reports it
    pub digest: Option<String>,
}

#[derive(serde::Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(serde::Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

/// The .AppImage file this program was started from, if any.
pub fn appimage() -> Option<PathBuf> {
    let p = std::env::var_os("APPIMAGE").filter(|p| !p.is_empty())?;
    let p = PathBuf::from(p);
    p.is_file().then_some(p)
}

/// What a launcher should start: the AppImage file, or else this program.
pub fn program_path() -> Option<PathBuf> {
    appimage().or_else(|| std::env::current_exe().ok())
}

/// The name of the release's AppImage for this processor: Task_Center-x86_64.AppImage
pub fn asset_name() -> String {
    format!("Task_Center-{}.AppImage", std::env::consts::ARCH)
}

/// "1.10.0" > "1.9.3"; a leading "v" and anything after '-' or '+' are ignored.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        let v = v.trim().trim_start_matches(['v', 'V']);
        let v = v.split(['-', '+']).next().unwrap_or(v);
        v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
    }
    let (mut a, mut b) = (parts(candidate), parts(current));
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(600)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .user_agent(concat!("task-center/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

pub fn latest() -> Result<Release, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut resp = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| e.to_string())?;
    let r: GhRelease = resp.body_mut().read_json().map_err(|e| e.to_string())?;
    if r.draft || r.prerelease {
        return Err("no stable release yet".into());
    }
    let want = asset_name();
    let asset = r.assets.into_iter().find(|a| a.name == want).map(|a| Asset {
        name: a.name,
        url: a.browser_download_url,
        size: a.size,
        digest: a.digest,
    });
    Ok(Release { version: r.tag_name.trim_start_matches(['v', 'V']).to_string(), page: r.html_url, asset })
}

/// Looks for a newer release in a thread. `quiet` (the automatic check): only
/// speak up when there is one. Otherwise (the menu) the answer always comes back.
pub fn check(quiet: bool, tx: Sender<Msg>, wake: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let msg = match latest() {
            Ok(r) if quiet && is_newer(&r.version, env!("CARGO_PKG_VERSION")) => Some(Msg::UpdateAvailable(r)),
            Ok(_) | Err(_) if quiet => None,
            result => Some(Msg::UpdateChecked(result)),
        };
        if let Some(m) = msg {
            let _ = tx.send(m);
            wake();
        }
    });
}

/// Downloads the release's AppImage next to the running one, checks it and puts
/// it in its place. The running program keeps working until it is restarted.
pub fn install(r: Release, tx: Sender<Msg>, wake: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let msg = match install_blocking(&r) {
            Ok(()) => Msg::UpdateInstalled(r.version.clone()),
            Err(e) => Msg::UpdateFailed(e),
        };
        let _ = tx.send(msg);
        wake();
    });
}

pub fn install_blocking(r: &Release) -> Result<(), String> {
    use sha2::Digest;
    use std::os::unix::fs::PermissionsExt;
    let target = appimage().ok_or("not running from an AppImage")?;
    let asset = r.asset.as_ref().ok_or_else(|| format!("the release has no {}", asset_name()))?;
    // follow a symlink (e.g. ~/bin/task-center -> ~/Apps/Task_Center.AppImage) and replace the real file
    let target = std::fs::canonicalize(&target).unwrap_or(target);
    let dir = target.parent().ok_or("bad AppImage path")?;
    let tmp = dir.join(format!(".{}.download", asset.name));
    let result = (|| -> Result<(), String> {
        let mut resp = agent().get(&asset.url).call().map_err(|e| e.to_string())?;
        let mut body = resp.body_mut().as_reader();
        let mut file = std::fs::File::create(&tmp).map_err(|e| format!("can't write to {}: {e}", dir.display()))?;
        let mut hasher = sha2::Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut total = 0u64;
        loop {
            let n = body.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            total += n as u64;
        }
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        if asset.size > 0 && total != asset.size {
            return Err(format!("download incomplete ({total} of {} bytes)", asset.size));
        }
        let hex: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if let Some(want) = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:"))
            && !want.eq_ignore_ascii_case(&hex)
        {
            return Err("the download is damaged (checksum mismatch)".into());
        }
        let mut head = [0u8; 4];
        std::fs::File::open(&tmp).and_then(|mut f| f.read_exact(&mut head)).map_err(|e| e.to_string())?;
        if &head != b"\x7fELF" {
            return Err("the download is not an AppImage".into());
        }
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
        // rename is atomic: the running copy keeps its open file, the next start gets the new one
        std::fs::rename(&tmp, &target).map_err(|e| format!("can't replace {}: {e}", target.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// `task-center --update`: updates the AppImage from the command line.
pub fn cli() -> i32 {
    let current = env!("CARGO_PKG_VERSION");
    let r = match latest() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("could not check for updates: {e}");
            return 1;
        }
    };
    if !is_newer(&r.version, current) {
        println!("{} {current} is up to date (latest release: {})", crate::actions::APP_NAME, r.version);
        return 0;
    }
    println!("updating {current} -> {}", r.version);
    match install_blocking(&r) {
        Ok(()) => {
            println!("installed {}; it starts next time", r.version);
            0
        }
        Err(e) => {
            eprintln!("update failed: {e} (download it from {RELEASES_PAGE})");
            1
        }
    }
}

/// Starts the (new) AppImage and lets this one quit.
pub fn restart() -> Result<(), String> {
    let path = appimage().ok_or("not running from an AppImage")?;
    std::process::Command::new(path)
        .args(std::env::args_os().skip(1))
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove("ARGV0")
        .env_remove("OWD")
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Opens a web page in the browser.
pub fn open_url(url: &str) {
    let child = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Ok(mut c) = child {
        // reap it so it doesn't linger as a zombie
        std::thread::spawn(move || c.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn versions() {
        assert!(is_newer("v1.0.1", "1.0.0"));
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(is_newer("2", "1.9"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("v1.0", "1.0.0"));
        assert!(!is_newer("0.9.0", "1.0.0"));
        assert!(!is_newer("1.0.0-rc1", "1.0.0"));
    }
}
