//! Turns a running app's systemd unit into a name and icon, using the
//! installed .desktop files and icon themes.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::util::unescape_unit;

#[derive(Clone, Debug)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub icon: Option<String>, // a file path
    /// what kind of program it is ("File Manager"), from GenericName
    pub generic: Option<String>,
    /// a sentence about it, from Comment
    pub comment: Option<String>,
}

impl AppEntry {
    /// a few words about the app, for its row
    pub fn about(&self) -> Option<String> {
        self.generic.clone().or_else(|| self.comment.clone())
    }
}

/// (Name, Icon, GenericName, Comment) of a .desktop file's main entry
fn parse_desktop(text: &str) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    let mut in_entry = false;
    let (mut name, mut icon, mut generic, mut comment) = (None, None, None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let field = |key: &str| line.strip_prefix(key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        if let Some(v) = field("Name=") {
            name.get_or_insert(v);
        } else if let Some(v) = field("Icon=") {
            icon.get_or_insert(v);
        } else if let Some(v) = field("GenericName=") {
            generic.get_or_insert(v);
        } else if let Some(v) = field("Comment=") {
            comment.get_or_insert(v);
        }
    }
    (name, icon, generic, comment)
}

pub struct Resolver {
    data_dirs: Vec<String>,
    cache: HashMap<String, Option<AppEntry>>,
    icon_cache: HashMap<String, Option<String>>,
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

impl Resolver {
    pub fn new() -> Self {
        let mut dirs = vec![];
        let h = home();
        dirs.push(std::env::var("XDG_DATA_HOME").unwrap_or(format!("{h}/.local/share")));
        dirs.push(format!("{h}/.local/share/flatpak/exports/share"));
        dirs.push("/var/lib/flatpak/exports/share".into());
        for d in std::env::var("XDG_DATA_DIRS").unwrap_or("/usr/local/share:/usr/share".into()).split(':') {
            if !d.is_empty() {
                dirs.push(d.trim_end_matches('/').to_string());
            }
        }
        dirs.push("/usr/share".into());
        let mut seen = std::collections::HashSet::new();
        dirs.retain(|d| seen.insert(d.clone()));
        Resolver { data_dirs: dirs, cache: HashMap::new(), icon_cache: HashMap::new() }
    }

    /// 'app-flatpak-org.foo.Bar-1234.scope' -> candidate application ids
    fn candidates(unit: &str) -> Vec<String> {
        let Some(rest) = unit.strip_prefix("app-") else { return vec![] };
        let rest = if let Some(r) = rest.strip_suffix(".scope") {
            // drop the trailing -<number>
            match r.rfind('-') {
                Some(i) if r[i + 1..].chars().all(|c| c.is_ascii_digit()) => &r[..i],
                _ => r,
            }
        } else if let Some(r) = rest.strip_suffix(".service") {
            match r.find('@') {
                Some(i) => &r[..i],
                None => r,
            }
        } else {
            rest
        };
        let rest = unescape_unit(rest);
        let mut c = vec![rest.clone()];
        if let Some((_, after)) = rest.split_once('-') {
            c.push(after.to_string()); // app-<launcher>-<id>
        }
        c
    }

    pub fn resolve(&mut self, unit: &str) -> Option<AppEntry> {
        if let Some(v) = self.cache.get(unit) {
            return v.clone();
        }
        let cands = Self::candidates(unit);
        let mut result = None;
        'outer: for c in &cands {
            for id in [c.clone(), c.to_lowercase()] {
                if let Some(e) = self.load_desktop(&id) {
                    result = Some(e);
                    break 'outer;
                }
            }
        }
        if result.is_none() && !unit.contains("@autostart") {
            if let Some(c) = cands.first() {
                // a program path -> its file name; a reverse-DNS id (org.foo.Bar) -> its last part
                let base = c.rsplit('/').next().unwrap_or(c);
                let name = if base.matches('.').count() >= 2 { base.rsplit('.').next().unwrap_or(base) } else { base }.to_string();
                result = Some(AppEntry { id: c.clone(), name, icon: None, generic: None, comment: None });
            }
        }
        self.cache.insert(unit.to_string(), result.clone());
        result
    }

    fn load_desktop(&mut self, id: &str) -> Option<AppEntry> {
        for d in self.data_dirs.clone() {
            let path = format!("{d}/applications/{id}.desktop");
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let (name, icon, generic, comment) = parse_desktop(&text);
            let icon = icon.and_then(|i| self.find_icon(&i));
            return Some(AppEntry { id: id.into(), name: name.unwrap_or(id.into()), icon, generic, comment });
        }
        None
    }

    /// The .desktop file an AppImage carries at the top of its mount folder
    /// (/tmp/.mount_<name><random>), with the icon next to it.
    pub fn embedded(&mut self, mount: &str) -> Option<AppEntry> {
        if !mount.starts_with("/tmp/.mount_") {
            return None;
        }
        let key = format!("embedded:{mount}");
        if let Some(v) = self.cache.get(&key) {
            return v.clone();
        }
        let found = fs::read_dir(mount).ok().and_then(|dir| {
            let path = dir.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "desktop"))?;
            let (name, icon, generic, comment) = parse_desktop(&fs::read_to_string(&path).ok()?);
            let icon = icon.and_then(|i| {
                ["png", "svg"].iter().map(|ext| format!("{mount}/{i}.{ext}")).find(|p| Path::new(p).is_file())
            });
            let id = path.file_stem()?.to_string_lossy().to_string();
            Some(AppEntry { name: name.unwrap_or(id.clone()), id, icon, generic, comment })
        });
        self.cache.insert(key, found.clone());
        found
    }

    pub fn find_icon(&mut self, name: &str) -> Option<String> {
        if name.starts_with('/') {
            return Path::new(name).exists().then(|| name.to_string());
        }
        if let Some(v) = self.icon_cache.get(name) {
            return v.clone();
        }
        let mut bases = vec![format!("{}/.icons", home())];
        for d in &self.data_dirs {
            bases.push(format!("{d}/icons"));
        }
        let themes = ["hicolor", "breeze", "breeze-dark", "Adwaita"];
        let subdirs = [
            "48x48/apps", "64x64/apps", "128x128/apps", "256x256/apps", "scalable/apps", "32x32/apps",
            "apps/48", "apps/64", "apps/32", "512x512/apps",
        ];
        let mut found = None;
        'search: for b in &bases {
            for t in themes {
                for s in subdirs {
                    for ext in ["png", "svg"] {
                        let p = format!("{b}/{t}/{s}/{name}.{ext}");
                        if Path::new(&p).exists() {
                            found = Some(p);
                            break 'search;
                        }
                    }
                }
            }
        }
        if found.is_none() {
            for ext in ["png", "svg"] {
                let p = format!("/usr/share/pixmaps/{name}.{ext}");
                if Path::new(&p).exists() {
                    found = Some(p);
                    break;
                }
            }
        }
        self.icon_cache.insert(name.to_string(), found.clone());
        found
    }
}
