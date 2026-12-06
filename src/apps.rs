//! The Apps tab: running apps (with their processes) and every other process.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use eframe::egui::{self, Align, FontId, Key, Layout, RichText, Sense, Ui, Vec2};
use egui_extras::{Column, TableBuilder};

use crate::actions;
use crate::icons::{self, Icon};
use crate::desktop::Resolver;
use crate::sys::{Proc, Snapshot, now_epoch};
use crate::util::{fmt_bytes, fmt_rate};
use crate::{Ctx, bold, dim, heavy};

/// the top-level sections, open at start
const GROUPS: [&str; 7] = ["apps", "flatpaks", "appimages", "containers", "user-services", "services", "procs"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Group,
    App,
    Proc,
}

#[derive(Clone, Debug)]
pub struct Node {
    key: String,
    kind: Kind,
    name: String,
    icon: Option<String>,
    pid: i32,
    pids: Vec<i32>,
    cpu: f64,
    mem: f64,
    disk: f64,
    gpu: f64,
    gpu_mem: f64,
    per_gpu: Vec<(f64, f64)>,
    proc: Option<Proc>,
    children: Vec<Node>,
    /// (engine, container id, container name) for a whole container
    container: Option<(&'static str, String, String)>,
    /// a container paused by its engine (its cgroup is frozen)
    frozen: bool,
    /// for a whole systemd service
    service: Option<Service>,
    /// a few words about the row, shown dim after its name
    note: String,
    /// more about it, when the pointer is on the note
    tip: Option<String>,
}

impl Node {
    fn new(kind: Kind, key: String, name: String) -> Self {
        Node {
            key,
            kind,
            name,
            icon: None,
            pid: 0,
            pids: vec![],
            cpu: 0.0,
            mem: 0.0,
            disk: 0.0,
            gpu: 0.0,
            gpu_mem: 0.0,
            per_gpu: vec![],
            proc: None,
            children: vec![],
            container: None,
            frozen: false,
            service: None,
            note: String::new(),
            tip: None,
        }
    }
    fn add(&mut self, o: &Node) {
        self.cpu += o.cpu;
        self.mem += o.mem;
        self.disk += o.disk;
        self.gpu += o.gpu;
        self.gpu_mem += o.gpu_mem;
        if self.per_gpu.len() < o.per_gpu.len() {
            self.per_gpu.resize(o.per_gpu.len(), (0.0, 0.0));
        }
        for (a, b) in self.per_gpu.iter_mut().zip(&o.per_gpu) {
            a.0 += b.0;
            a.1 += b.1;
        }
    }
    fn matches(&self, q: &str) -> bool {
        self.name.to_lowercase().contains(q)
            || self.note.to_lowercase().contains(q)
            || self.service.as_ref().is_some_and(|s| s.unit.to_lowercase().contains(q))
            || (self.pid != 0 && self.pid.to_string() == q) || self.children.iter().any(|c| c.matches(q))
    }
    /// suspended: a stopped process, a paused container, or an app whose processes are all stopped
    fn stopped(&self) -> bool {
        if self.frozen {
            return true;
        }
        match &self.proc {
            Some(p) => matches!(p.state, 'T' | 't'),
            None => !self.children.is_empty() && self.children.iter().all(|c| c.stopped()),
        }
    }
    /// every process in this row and below it, with its start time
    fn procs(&self, out: &mut Vec<(i32, u64)>) {
        if let Some(p) = &self.proc {
            out.push((p.pid, p.start_ticks));
        }
        for c in &self.children {
            c.procs(out);
        }
    }
    fn target(&self) -> actions::Target {
        let mut pids = vec![];
        self.procs(&mut pids);
        match &self.container {
            Some((engine, id, name)) => actions::Target { key: self.key.clone(), name: name.clone(), pids, container: Some((*engine, id.clone())) },
            None => actions::Target { key: self.key.clone(), name: self.name.clone(), pids, container: None },
        }
    }
}

/// A systemd service, a row with its processes.
#[derive(Clone, Debug, PartialEq)]
struct Service {
    unit: String,
    /// None for a system service; else the user whose own systemd runs it
    user: Option<String>,
    /// run by this user's systemd, so `systemctl --user` reaches it
    mine: bool,
    description: String,
}

impl Service {
    /// shown dim after the name
    fn note(&self) -> String {
        let mut parts = vec![];
        if !self.description.is_empty() && self.description != self.unit {
            parts.push(self.description.clone());
        }
        if let (Some(u), false) = (&self.user, self.mine) {
            parts.push(format!("of {u}"));
        }
        parts.join("  ·  ")
    }
    fn tooltip(&self) -> String {
        let unit = &self.unit;
        match (&self.user, self.mine) {
            (None, _) => format!("System service {unit}\nsystemctl status {unit}"),
            (Some(_), true) => format!("Your user service {unit}\nsystemctl --user status {unit}"),
            (Some(u), false) => format!("A user service of {u}\nsudo systemctl --user -M {u}@ status {unit}"),
        }
    }
    /// Stop asks systemd, which also stops what the service started
    fn stoppable(&self) -> bool {
        self.user.is_none() || self.mine
    }
}

/// The app's kind ("File Manager") after its name, its longer comment when pointed at.
fn set_about(n: &mut Node, e: &crate::desktop::AppEntry) {
    n.note = e.about().unwrap_or_default();
    n.tip = e.comment.clone().filter(|c| *c != n.note);
}

/// How long something has run, in words: "5 min", "3 h", "2 days", "3 weeks".
fn fmt_age(secs: f64) -> String {
    let m = (secs.max(0.0) / 60.0) as u64;
    let plural = |n: u64, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    match m {
        0..60 => format!("{m} min"),
        60..1440 => format!("{} h", m / 60),
        1440..20160 => plural(m / 1440, "day"),
        _ => plural(m / 10080, "week"),
    }
}

/// A service's name for the list: D-Bus starts its services as
/// dbus-:1.3-org.kde.kwalletd6@0.service, shown as "D-Bus: org.kde.kwalletd6".
fn service_label(unit: &str) -> String {
    match unit.strip_prefix("dbus-:").and_then(|r| r.split_once('-')) {
        Some((_, name)) => format!("D-Bus: {}", name.trim_end_matches(".service").split('@').next().unwrap_or(name)),
        None => unit.to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum SortCol {
    Name,
    Pid,
    Cpu,
    Mem,
    Disk,
    Gpu,
    GpuMem,
    GpuN(usize),
    GpuMemN(usize),
}

struct Flat {
    depth: usize,
    key: String,
    kind: Kind,
    name: String,
    icon: Option<String>,
    pid: i32,
    cpu: f64,
    mem: f64,
    disk: f64,
    gpu: f64,
    gpu_mem: f64,
    per_gpu: Vec<(f64, f64)>,
    has_children: bool,
    service: Option<Service>,
    note: String,
    tip: Option<String>,
}

pub struct Apps {
    resolver: Resolver,
    roots: Vec<Node>,
    expanded: HashSet<String>,
    selected: Option<String>,
    sort: SortCol,
    descending: bool,
    has_gpu: bool,
    /// names of the graphics cards; with two or more each gets its own columns
    gpu_names: Vec<String>,
    gpu_ids: Vec<String>,
    n_apps: usize,
    n_procs: usize,
    n_containers: usize,
    confirm_kill: Option<actions::Target>,
    details: Option<String>,
    /// row under the pointer (or with its menu open) last frame and its index then;
    /// when re-sorting moves it, the list scrolls by as much so it stays under the pointer
    pin: Option<(String, usize)>,
    /// the list's scroll offset last frame
    scroll_y: f32,
    /// (key, name) of the row the list is scoped into: only it and what is below it show
    scope: Option<(String, String)>,
    /// rows closed while scoped; everything else below the scoped row is open
    scope_closed: HashSet<String>,
    /// a row to scroll to next frame
    reveal: Option<String>,
}

/// What the Apps tab remembers between runs.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AppsState {
    sort: Option<SortCol>,
    descending: Option<bool>,
    /// open rows: groups and apps (not single processes, their keys change every run)
    expanded: Option<Vec<String>>,
}

impl Apps {
    pub fn state(&self) -> AppsState {
        let mut expanded: Vec<String> = self
            .expanded
            .iter()
            // process rows are "p<pid>-<start>"
            .filter(|k| !(k.starts_with('p') && k[1..].starts_with(|c: char| c.is_ascii_digit())))
            .cloned()
            .collect();
        expanded.sort();
        AppsState { sort: Some(self.sort), descending: Some(self.descending), expanded: Some(expanded) }
    }

    pub fn restore(&mut self, s: AppsState) {
        if let Some(sort) = s.sort {
            // a per-GPU column only while that GPU is still there
            let gpus = self.gpu_names.len();
            let ok = match sort {
                SortCol::GpuN(i) | SortCol::GpuMemN(i) => i < gpus,
                SortCol::Gpu | SortCol::GpuMem => self.has_gpu,
                _ => true,
            };
            if ok {
                self.sort = sort;
                self.descending = s.descending.unwrap_or(self.descending);
            }
        }
        if let Some(e) = s.expanded {
            self.expanded = e.into_iter().collect();
        }
    }

    /// `gpus`: (card id, name) of each graphics card, in the Performance tab's order
    pub fn new(gpus: Vec<(String, String)>) -> Self {
        let gpu_ids: Vec<String> = gpus.iter().map(|g| g.0.clone()).collect();
        let gpu_names: Vec<String> = gpus.into_iter().map(|g| g.1).collect();
        let has_gpu = !gpu_names.is_empty();
        let expanded: HashSet<String> = GROUPS.iter().map(|g| g.to_string()).collect();
        Apps {
            resolver: Resolver::new(),
            roots: vec![],
            expanded,
            selected: None,
            sort: SortCol::Cpu,
            descending: true,
            has_gpu,
            gpu_names,
            gpu_ids,
            n_apps: 0,
            n_procs: 0,
            n_containers: 0,
            confirm_kill: None,
            details: None,
            pin: None,
            scroll_y: 0.0,
            scope: None,
            scope_closed: HashSet::new(),
            reveal: None,
        }
    }

    pub fn ingest(&mut self, s: &Snapshot) {
        let by_pid: HashMap<i32, &Proc> = s.procs.iter().map(|p| (p.pid, p)).collect();
        let user_managers: HashSet<i32> =
            s.procs.iter().filter(|p| p.name == "systemd" && p.pid != 1).map(|p| p.pid).collect();
        let mut apps: Vec<(crate::desktop::AppEntry, Vec<i32>)> = vec![];
        let mut app_of: HashSet<i32> = HashSet::new();
        // processes in containers, keyed by (engine, container id)
        let mut containers: Vec<((&'static str, String), Vec<i32>)> = vec![];
        // AppImage processes that don't belong to a desktop app, keyed by mount folder
        let mut appimages: Vec<(String, Vec<i32>)> = vec![];
        // Chromium and Electron programs move themselves into a scope of their own once
        // started (app-<id>-<their pid>.scope). The children they started before that stay
        // in the cgroup they were started in, and tell which app started them: everything
        // in such a scope belongs to that app.
        fn own_scope(p: &Proc) -> Option<&str> {
            p.app_unit.as_deref().filter(|u| {
                u.strip_suffix(".scope").and_then(|u| u.rsplit_once('-')).is_some_and(|(_, n)| n == p.pid.to_string())
            })
        }
        let mut moved: HashMap<&str, &Proc> = HashMap::new(); // a scope -> a process in the cgroup its program left
        for p in &s.procs {
            let Some(unit) = own_scope(p) else { continue };
            let left = s.procs.iter().find(|c| {
                c.ppid == p.pid
                    && c.app_unit != p.app_unit
                    && own_scope(c).is_none()
                    && (c.app_unit.is_some() || c.appimage.is_some() || c.container.is_some())
            });
            if let Some(c) = left {
                moved.insert(unit, c);
            }
        }
        // the process whose cgroup tells p's app
        fn placed<'a>(p: &'a Proc, moved: &HashMap<&str, &'a Proc>) -> &'a Proc {
            let mut q = p;
            for _ in 0..8 {
                match q.app_unit.as_deref().and_then(|u| moved.get(u)) {
                    Some(c) if c.pid != p.pid => q = c,
                    _ => break,
                }
            }
            q
        }
        for p in &s.procs {
            let q = placed(p, &moved);
            if let Some((engine, id)) = &q.container {
                app_of.insert(p.pid);
                let key = (*engine, id.to_string());
                match containers.iter_mut().find(|c| c.0 == key) {
                    Some(c) => c.1.push(p.pid),
                    None => containers.push((key, vec![p.pid])),
                }
                continue;
            }
            if let Some(entry) = q.app_unit.as_ref().and_then(|u| self.resolver.resolve(u)) {
                app_of.insert(p.pid);
                match apps.iter_mut().find(|a| a.0.id == entry.id) {
                    Some(a) => a.1.push(p.pid),
                    None => apps.push((entry, vec![p.pid])),
                }
                continue;
            }
            if let Some(m) = &q.appimage {
                app_of.insert(p.pid);
                match appimages.iter_mut().find(|a| a.0 == **m) {
                    Some(a) => a.1.push(p.pid),
                    None => appimages.push((m.to_string(), vec![p.pid])),
                }
            }
        }

        // an AppImage's runtime process (its command is the .AppImage file) and the program
        // it mounted (started with the same argv[0], or its parent or child): one app
        let mut i = 0;
        while i < appimages.len() {
            if !appimages[i].0.starts_with("/tmp/.mount_") {
                let (file, runtime) = (&appimages[i].0, &appimages[i].1);
                let related = |ps: &Vec<i32>| {
                    ps.iter().any(|p| {
                        by_pid[p].cmd.split(' ').next() == Some(file.as_str())
                            || runtime.iter().any(|q| by_pid[p].ppid == *q || by_pid[q].ppid == *p)
                    })
                };
                if let Some(j) = appimages.iter().position(|(m, ps)| m.starts_with("/tmp/.mount_") && related(ps)) {
                    let (_, pids) = appimages.remove(i);
                    let j = if j > i { j - 1 } else { j };
                    appimages[j].1.extend(pids);
                    continue;
                }
            }
            i += 1;
        }

        // What an app started belongs to it, also when it sits in a cgroup of its own
        // (an app that puts its helpers into their own scopes or slices): a process
        // that is in no app by itself goes to the nearest ancestor that is in one.
        let apps_own: Vec<usize> = apps.iter().map(|a| a.1.len()).collect();
        let mut owner: HashMap<i32, (bool, usize)> = HashMap::new(); // pid -> (is an AppImage, index)
        for (i, a) in apps.iter().enumerate() {
            owner.extend(a.1.iter().map(|p| (*p, (false, i))));
        }
        for (i, a) in appimages.iter().enumerate() {
            owner.extend(a.1.iter().map(|p| (*p, (true, i))));
        }
        for p in &s.procs {
            if app_of.contains(&p.pid) {
                continue;
            }
            // up the parents, until one is in an app, or init or the user's systemd is reached
            let mut chain = vec![p.pid];
            let mut found = None;
            let mut at = p.ppid;
            while chain.len() < 64 && at > 1 && !user_managers.contains(&at) && !chain.contains(&at) {
                if let Some(o) = owner.get(&at) {
                    found = Some(*o);
                    break;
                }
                // a parent in a container is not in an app, and neither are its children
                let Some(parent) = by_pid.get(&at).filter(|q| !app_of.contains(&q.pid)) else { break };
                chain.push(at);
                at = parent.ppid;
            }
            if let Some((appimage, i)) = found {
                for pid in chain {
                    app_of.insert(pid);
                    owner.insert(pid, (appimage, i));
                    if appimage { appimages[i].1.push(pid) } else { apps[i].1.push(pid) }
                }
            }
        }

        let proc_node = |p: &Proc| {
            let mut n = Node::new(Kind::Proc, format!("p{}-{}", p.pid, p.started as u64), p.name.clone());
            n.pid = p.pid;
            n.pids = vec![p.pid];
            n.cpu = p.cpu;
            n.mem = p.mem;
            n.disk = p.disk;
            n.gpu = p.gpu;
            n.gpu_mem = p.gpu_mem;
            n.per_gpu = p.per_gpu.clone();
            n.proc = Some(p.clone());
            n
        };

        // a tree inside a set of pids: children are processes whose parent is in the set
        fn build(pids: &[i32], skip: &HashSet<i32>, by_pid: &HashMap<i32, &Proc>, mk: &dyn Fn(&Proc) -> Node) -> Vec<Node> {
            let set: HashSet<i32> = pids.iter().copied().collect();
            let mut kids: HashMap<i32, Vec<i32>> = HashMap::new();
            let mut roots = vec![];
            for &pid in pids {
                let ppid = by_pid[&pid].ppid;
                if set.contains(&ppid) && !skip.contains(&ppid) && ppid != pid {
                    kids.entry(ppid).or_default().push(pid);
                } else {
                    roots.push(pid);
                }
            }
            fn total(pid: i32, kids: &HashMap<i32, Vec<i32>>, by_pid: &HashMap<i32, &Proc>, mk: &dyn Fn(&Proc) -> Node, depth: usize) -> Node {
                let mut n = mk(by_pid[&pid]);
                if depth < 64 {
                    for &c in kids.get(&pid).map(|v| v.as_slice()).unwrap_or(&[]) {
                        let child = total(c, kids, by_pid, mk, depth + 1);
                        n.add(&child);
                        n.children.push(child);
                    }
                }
                n
            }
            roots.into_iter().map(|p| total(p, &kids, by_pid, mk, 0)).collect()
        }

        let mut group_apps = Node::new(Kind::Group, "apps".into(), "Apps".into());
        let mut group_flatpak = Node::new(Kind::Group, "flatpaks".into(), "Flatpak apps".into());
        let mut group_appimage = Node::new(Kind::Group, "appimages".into(), "AppImages".into());
        let mut group_containers = Node::new(Kind::Group, "containers".into(), "Containers".into());
        for ((entry, pids), own) in apps.iter().zip(apps_own) {
            let mut a = Node::new(Kind::App, format!("a-{}", entry.id), entry.name.clone());
            a.icon = entry.icon.clone();
            set_about(&mut a, entry);
            a.pids = pids.clone();
            a.pid = *pids.iter().min().unwrap_or(&0);
            a.children = build(pids, &HashSet::new(), &by_pid, &proc_node);
            for c in a.children.clone() {
                a.add(&c);
            }
            // what kind of app it is, is told by its own processes, not by the ones it started
            let flatpak = pids[..own].iter().any(|p| by_pid[p].app_unit.as_deref().is_some_and(|u| u.starts_with("app-flatpak-")));
            let appimage = pids[..own].iter().any(|p| by_pid[p].appimage.is_some());
            if flatpak {
                group_flatpak.children.push(a);
            } else if appimage {
                group_appimage.children.push(a);
            } else {
                group_apps.children.push(a);
            }
        }
        for (mount, pids) in &appimages {
            // name it after the .AppImage file that was started, else the program inside
            let file = pids.iter().find_map(|p| {
                let first = by_pid[p].cmd.split(' ').next().unwrap_or("").to_string();
                first.to_lowercase().ends_with(".appimage").then(|| {
                    let base = first.rsplit('/').next().unwrap_or(&first).to_string();
                    base[..base.len() - ".appimage".len()].to_string()
                })
            });
            let root = pids.iter().min_by_key(|p| by_pid[*p].started as u64).copied().unwrap_or(0);
            let name = file.unwrap_or_else(|| by_pid.get(&root).map(|p| p.name.clone()).unwrap_or(mount.clone()));
            // the AppImage's own .desktop file names it better
            let inside = self.resolver.embedded(mount);
            let mut a = Node::new(Kind::App, format!("ai-{mount}"), inside.as_ref().map(|e| e.name.clone()).unwrap_or(name));
            if let Some(e) = &inside {
                a.icon = e.icon.clone();
                set_about(&mut a, e);
            }
            a.pids = pids.clone();
            a.pid = root;
            a.children = build(pids, &HashSet::new(), &by_pid, &proc_node);
            for c in a.children.clone() {
                a.add(&c);
            }
            group_appimage.children.push(a);
        }
        for ((engine, id), pids) in &containers {
            let known = s.containers.iter().find(|c| c.engine == *engine && (c.id.starts_with(id.as_str()) || id.starts_with(&c.id)));
            let short = &id[..id.len().min(12)];
            let name = known.map(|c| c.name.clone()).unwrap_or_else(|| short.to_string());
            let mut a = Node::new(Kind::App, format!("c-{id}"), name);
            let image = known.map(|c| c.image.as_str()).filter(|i| !i.is_empty());
            let since = pids.iter().map(|p| by_pid[p].started).fold(f64::INFINITY, f64::min);
            let mut note: Vec<String> = vec![engine.to_string()];
            note.extend(image.map(|i| i.to_string()));
            if since.is_finite() {
                note.push(format!("up {}", fmt_age(now_epoch() - since)));
            }
            a.note = note.join("  ·  ");
            a.tip = Some(format!("{engine} container {}{}", known.map(|c| c.id.as_str()).unwrap_or(id), image.map(|i| format!("\nfrom the image {i}")).unwrap_or_default()));
            a.icon = None;
            let full_id = known.map(|c| c.id.clone()).unwrap_or_else(|| id.clone());
            a.container = Some((*engine, full_id, known.map(|c| c.name.clone()).unwrap_or_else(|| short.to_string())));
            a.frozen = pids.iter().any(|p| cgroup_frozen(&by_pid[p].cgroup));
            a.pids = pids.clone();
            a.pid = *pids.iter().min().unwrap_or(&0);
            a.children = build(pids, &HashSet::new(), &by_pid, &proc_node);
            for c in a.children.clone() {
                a.add(&c);
            }
            group_containers.children.push(a);
        }
        // the rest of what systemd's services run: grouped by service, system services and
        // each user's own (keyed by the user's systemd, user@<uid>.service)
        let mut services: Vec<((String, String), Vec<i32>)> = vec![];
        for p in &s.procs {
            if app_of.contains(&p.pid) {
                continue;
            }
            let Some(unit) = &p.service else { continue };
            let manager = p.cgroup.split('/').find(|x| x.starts_with("user@") && x.ends_with(".service")).unwrap_or("");
            app_of.insert(p.pid);
            let key = (manager.to_string(), unit.to_string());
            match services.iter_mut().find(|x| x.0 == key) {
                Some(x) => x.1.push(p.pid),
                None => services.push((key, vec![p.pid])),
            }
        }
        let my_uid = unsafe { libc::getuid() };
        let mut group_services = Node::new(Kind::Group, "services".into(), "System services".into());
        let mut group_user_services = Node::new(Kind::Group, "user-services".into(), "User services".into());
        for ((manager, unit), pids) in &services {
            let uid = manager.strip_prefix("user@").and_then(|m| m.strip_suffix(".service")).and_then(|u| u.parse::<u32>().ok());
            let mine = uid == Some(my_uid);
            // the service lists are of the system's and this user's systemd
            let list = if uid.is_none() { Some(&s.services_system) } else if mine { Some(&s.services_user) } else { None };
            let description = list.and_then(|l| l.iter().find(|u| u.unit == *unit)).map(|u| u.description.clone()).unwrap_or_default();
            let mut a = Node::new(Kind::App, format!("s-{manager}-{unit}"), service_label(unit));
            let svc = Service { unit: unit.clone(), user: uid.map(|_| by_pid[&pids[0]].user.clone()), mine, description };
            a.note = svc.note();
            a.tip = Some(svc.tooltip());
            a.service = Some(svc);
            a.pids = pids.clone();
            a.pid = pids.iter().min_by_key(|p| by_pid[*p].start_ticks).copied().unwrap_or(0);
            a.children = build(pids, &HashSet::new(), &by_pid, &proc_node);
            for c in a.children.clone() {
                a.add(&c);
            }
            if uid.is_some() { group_user_services.children.push(a) } else { group_services.children.push(a) }
        }
        let other: Vec<i32> = s.procs.iter().map(|p| p.pid).filter(|p| !app_of.contains(p)).collect();
        let mut skip = user_managers;
        skip.insert(1);
        let mut group_procs = Node::new(Kind::Group, "procs".into(), "Processes".into());
        group_procs.children = build(&other, &skip, &by_pid, &proc_node);
        self.n_apps = group_apps.children.len() + group_flatpak.children.len() + group_appimage.children.len();
        self.n_containers = group_containers.children.len();
        self.n_procs = s.procs.len();
        let mut roots = vec![group_apps];
        for g in [group_flatpak, group_appimage, group_containers, group_user_services, group_services] {
            if !g.children.is_empty() {
                roots.push(g);
            }
        }
        roots.push(group_procs);
        self.roots = roots;
    }

    /// "Group: child, child, …" lines, for the self-test
    pub fn summary(&self) -> Vec<String> {
        self.roots
            .iter()
            .map(|g| {
                let kids: Vec<String> = g.children.iter().take(8).map(|c| format!("{} [{} procs]", c.name, c.pids.len().max(1))).collect();
                format!("{} ({}): {}", g.name, g.children.len(), kids.join(", "))
            })
            .collect()
    }

    fn find(&self, key: &str) -> Option<&Node> {
        fn f<'a>(nodes: &'a [Node], key: &str) -> Option<&'a Node> {
            for n in nodes {
                if n.key == key {
                    return Some(n);
                }
                if let Some(x) = f(&n.children, key) {
                    return Some(x);
                }
            }
            None
        }
        f(&self.roots, key)
    }

    /// the keys of the rows above `key`, outermost first
    fn ancestors(&self, key: &str) -> Option<Vec<String>> {
        fn f(nodes: &[Node], key: &str) -> Option<Vec<String>> {
            for n in nodes {
                if n.key == key {
                    return Some(vec![]);
                }
                if let Some(mut path) = f(&n.children, key) {
                    path.insert(0, n.key.clone());
                    return Some(path);
                }
            }
            None
        }
        f(&self.roots, key)
    }

    fn is_open(&self, key: &str) -> bool {
        if self.scope.is_some() { !self.scope_closed.contains(key) } else { self.expanded.contains(key) }
    }

    fn set_open(&mut self, key: &str, open: bool) {
        match (self.scope.is_some(), open) {
            (true, true) => self.scope_closed.remove(key),
            (true, false) => self.scope_closed.insert(key.to_string()),
            (false, true) => self.expanded.insert(key.to_string()),
            (false, false) => self.expanded.remove(key),
        };
    }

    /// Shows only `key`'s row and everything below it, all open.
    fn enter_scope(&mut self, key: &str) {
        let Some(n) = self.find(key) else { return };
        self.scope = Some((key.to_string(), n.name.clone()));
        self.scope_closed.clear();
        self.selected = Some(key.to_string());
        self.reveal = Some(key.to_string());
        self.pin = None;
    }

    /// Back to the whole list, with the row that was scoped into shown and selected.
    fn leave_scope(&mut self) {
        let Some((key, _)) = self.scope.take() else { return };
        self.scope_closed.clear();
        if let Some(path) = self.ancestors(&key) {
            self.expanded.extend(path);
            self.selected = Some(key.clone());
            self.reveal = Some(key);
        }
        self.pin = None;
    }

    fn flatten(&self, filter: &str) -> Vec<Flat> {
        let mut out = vec![];
        let q = filter.trim().to_lowercase();
        let (sort, desc) = (self.sort, self.descending);
        fn cmp(a: &Node, b: &Node, sort: SortCol) -> std::cmp::Ordering {
            let f = |x: f64, y: f64| x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal);
            match sort {
                SortCol::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortCol::Pid => a.pid.cmp(&b.pid),
                SortCol::Cpu => f(a.cpu, b.cpu),
                SortCol::Mem => f(a.mem, b.mem),
                SortCol::Disk => f(a.disk, b.disk),
                SortCol::Gpu => f(a.gpu, b.gpu),
                SortCol::GpuMem => f(a.gpu_mem, b.gpu_mem),
                SortCol::GpuN(i) => f(a.per_gpu.get(i).map_or(0.0, |x| x.0), b.per_gpu.get(i).map_or(0.0, |x| x.0)),
                SortCol::GpuMemN(i) => f(a.per_gpu.get(i).map_or(0.0, |x| x.1), b.per_gpu.get(i).map_or(0.0, |x| x.1)),
            }
        }
        #[allow(clippy::too_many_arguments)]
        fn walk(
            nodes: &[Node],
            depth: usize,
            out: &mut Vec<Flat>,
            open: &dyn Fn(&str) -> bool,
            q: &str,
            sort: SortCol,
            desc: bool,
        ) {
            let mut v: Vec<&Node> = nodes.iter().filter(|n| n.kind == Kind::Group || q.is_empty() || n.matches(q)).collect();
            if depth > 0 {
                v.sort_by(|a, b| {
                    let o = cmp(a, b, sort);
                    let o = if desc { o.reverse() } else { o };
                    o.then_with(|| a.pid.cmp(&b.pid))
                });
            }
            for n in v {
                out.push(Flat {
                    depth,
                    key: n.key.clone(),
                    kind: n.kind,
                    name: n.name.clone(),
                    icon: n.icon.clone(),
                    pid: n.pid,
                    cpu: n.cpu,
                    mem: n.mem,
                    disk: n.disk,
                    gpu: n.gpu,
                    gpu_mem: n.gpu_mem,
                    per_gpu: n.per_gpu.clone(),
                    has_children: !n.children.is_empty(),
                    service: n.service.clone(),
                    note: n.note.clone(),
                    tip: n.tip.clone(),
                });
                // while searching, open everything that matches
                if !n.children.is_empty() && (open(&n.key) || !q.is_empty()) {
                    walk(&n.children, depth + 1, out, open, q, sort, desc);
                }
            }
        }
        // scoped: the scoped row is the only one at the top
        let nodes = match &self.scope {
            Some((key, _)) => self.find(key).map(std::slice::from_ref).unwrap_or(&[]),
            None => &self.roots,
        };
        walk(nodes, 0, &mut out, &|k| self.is_open(k), &q, sort, desc);
        out
    }

    // ------------------------------------------------------------- actions
    fn act(&mut self, what: &str, ctx: &Ctx) {
        let Some(key) = self.selected.clone() else { return };
        let Some(n) = self.find(&key).cloned() else { return };
        if n.kind == Kind::Group {
            return;
        }
        if let (Some(svc), "stop") = (&n.service, what)
            && svc.stoppable()
        {
            actions::control_service(svc.unit.clone(), svc.user.is_some(), "StopUnit", &ctx.pending, ctx.tx.clone(), ctx.waker());
            return;
        }
        let sig = match what {
            "stop" => libc::SIGTERM,
            "kill" => {
                self.confirm_kill = Some(n.target());
                return;
            }
            "suspend" => {
                if n.stopped() { libc::SIGCONT } else { libc::SIGSTOP }
            }
            "int" => libc::SIGINT,
            "hup" => libc::SIGHUP,
            "usr1" => libc::SIGUSR1,
            "usr2" => libc::SIGUSR2,
            _ => return,
        };
        send(n.target(), sig, ctx);
    }

    pub fn ui(&mut self, ui: &mut Ui, s: &Arc<Snapshot>, filter: &str, ctx: &Ctx) {
        // the scoped row's processes have all ended
        if let Some((key, name)) = self.scope.clone()
            && self.find(&key).is_none()
        {
            self.scope = None;
            self.scope_closed.clear();
            self.pin = None;
            ctx.toast(format!("{name} has ended"));
        }
        if self.scope.is_some()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.ctx().input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
        {
            self.leave_scope();
        }
        let selected_node = self.selected.as_ref().and_then(|k| self.find(k)).cloned();
        let can_act = selected_node.as_ref().map(|n| n.kind != Kind::Group).unwrap_or(false);
        let stopped = selected_node.as_ref().map(|n| n.stopped()).unwrap_or(false);

        // keyboard
        let (sdel, del, info) = ui.ctx().input_mut(|i| {
            (
                // Shift+Delete first: a plain-Delete match would also accept it
                i.consume_key(egui::Modifiers::SHIFT, Key::Delete),
                i.consume_key(egui::Modifiers::NONE, Key::Delete),
                i.consume_key(egui::Modifiers::COMMAND, Key::I),
            )
        });
        if can_act && !ui.ctx().egui_wants_keyboard_input() {
            if del {
                self.act("stop", ctx);
            }
            if sdel {
                self.act("kill", ctx);
            }
        }
        if can_act && info {
            self.details = self.selected.clone();
        }

        egui::Frame::new().inner_margin(egui::Margin { left: 20, right: 20, top: 12, bottom: 8 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                let scoped = self.scope.as_ref().and_then(|(k, _)| self.find(k));
                if let Some(n) = scoped {
                    let back = icons::button(ui, Icon::ChevronLeft, "All processes", true).on_hover_text("Back to the whole list (Esc)");
                    ui.add_space(6.0);
                    let title = n.name.clone();
                    let count = n.pids.len().max(1);
                    let what = match &n.proc {
                        Some(p) => format!("PID {}  ·  {count} process{}", p.pid, if count == 1 { "" } else { "es" }),
                        None => format!("{count} process{}", if count == 1 { "" } else { "es" }),
                    };
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.add(egui::Label::new(RichText::new(title).font(FontId::new(22.0, heavy()))).truncate());
                        ui.label(RichText::new(what).color(dim(ui)));
                    });
                    if back.clicked() {
                        self.leave_scope();
                    }
                } else {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let n = self.n_apps;
                        ui.label(RichText::new(format!("{n} Running App{}", if n == 1 { "" } else { "s" })).font(FontId::new(22.0, heavy())));
                        let c = self.n_containers;
                        let extra = if c > 0 { format!(" · {c} container{}", if c == 1 { "" } else { "s" }) } else { String::new() };
                        ui.label(RichText::new(format!("{} running processes{extra}", self.n_procs)).color(dim(ui)));
                    });
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icons::button(ui, Icon::Info, "Details", can_act).clicked() {
                        self.details = self.selected.clone();
                    }
                    let (icon, label) = if stopped { (Icon::Play, "Continue") } else { (Icon::Pause, "Suspend") };
                    if icons::button(ui, icon, label, can_act).clicked() {
                        self.act("suspend", ctx);
                    }
                    if icons::button(ui, Icon::Close, "Force stop", can_act).clicked() {
                        self.act("kill", ctx);
                    }
                    if icons::button(ui, Icon::Stop, "Stop", can_act).clicked() {
                        self.act("stop", ctx);
                    }
                    if icons::button(ui, Icon::Collapse, "Collapse all", true).clicked() {
                        match self.scope.as_ref().and_then(|(k, _)| self.find(k)) {
                            // close everything below the scoped row
                            Some(n) => {
                                fn closed(nodes: &[Node], out: &mut HashSet<String>) {
                                    for c in nodes.iter().filter(|c| !c.children.is_empty()) {
                                        out.insert(c.key.clone());
                                        closed(&c.children, out);
                                    }
                                }
                                let mut out = HashSet::new();
                                closed(&n.children, &mut out);
                                self.scope_closed = out;
                            }
                            None => self.expanded.retain(|k| GROUPS.contains(&k.as_str())),
                        }
                    }
                    // other users' disk use, program and graphics use can only be read by root
                    let on = crate::root::active();
                    let busy = ctx.pending.is_busy("root");
                    let b = ui
                        .add_enabled(!busy, egui::Button::new("Read as administrator").selected(on).min_size(egui::vec2(0.0, 34.0)))
                        .on_hover_text(if on {
                            "Other users' processes show their disk use, program and graphics use, read as root. Click to stop."
                        } else {
                            "Only root may read the disk use, program and graphics use of other users' processes. \
                             Runs a small script as root that reads them; asks for your password."
                        });
                    if b.clicked() {
                        if on {
                            crate::root::stop();
                            ctx.toast("Stopped reading as administrator");
                        } else {
                            actions::read_as_root(&ctx.pending, ctx.tx.clone(), ctx.waker());
                        }
                    }
                });
            });
        });

        let flat = self.flatten(filter);
        // how many rows the pinned row moved since last frame
        let moved = self.pin.as_ref().and_then(|(k, i)| flat.iter().position(|f| &f.key == k).map(|j| j as f32 - *i as f32));
        let sort_before = (self.sort, self.descending);
        let mut menu_row: Option<String> = None;
        let mut hovered_row: Option<String> = None;
        // arrow keys move the selection, Left/Right close/open a row, Enter shows details
        let mut scroll_to = self.reveal.take().and_then(|k| flat.iter().position(|f| f.key == k));
        if !ui.ctx().egui_wants_keyboard_input() && !flat.is_empty() {
            let (up, down, left, right, enter) = ui.ctx().input_mut(|i| {
                (
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowLeft),
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowRight),
                    i.consume_key(egui::Modifiers::NONE, Key::Enter),
                )
            });
            let cur = self.selected.as_ref().and_then(|k| flat.iter().position(|f| &f.key == k));
            let next = match (cur, up, down) {
                (None, true, _) | (None, _, true) => Some(0),
                (Some(i), true, _) => Some(i.saturating_sub(1)),
                (Some(i), _, true) => Some((i + 1).min(flat.len() - 1)),
                _ => None,
            };
            if let Some(n) = next {
                self.selected = Some(flat[n].key.clone());
                scroll_to = Some(n);
            }
            if let Some(i) = cur {
                let f = &flat[i];
                if right && f.has_children {
                    self.set_open(&f.key, true);
                }
                if left {
                    self.set_open(&f.key, false);
                }
                if enter {
                    if f.kind == Kind::Group {
                        self.set_open(&f.key, !self.is_open(&f.key));
                    } else {
                        self.details = Some(f.key.clone());
                    }
                }
            }
        }
        let mem_pct = if s.mem.total > 0.0 { s.mem.used / s.mem.total * 100.0 } else { 0.0 };
        let busy = s.disks.values().map(|d| d.busy).fold(0.0, f64::max);
        let gpu_util = s.gpus.values().filter_map(|g| g.util).fold(0.0, f64::max);
        let mut headers = vec![
            (SortCol::Name, "Name".to_string(), String::new()),
            (SortCol::Pid, "PID".into(), String::new()),
            (SortCol::Cpu, "CPU".into(), format!("{:.0}%", s.cpu.total)),
            (SortCol::Mem, "Memory".into(), format!("{mem_pct:.0}%")),
            (SortCol::Disk, "Disk".into(), format!("{busy:.0}%")),
        ];
        let split = self.gpu_names.len() > 1;
        if split {
            // one usage and one memory column per graphics card, named like the Performance tab
            for i in 0..self.gpu_names.len() {
                let u = self.gpu_ids.get(i).and_then(|id| s.gpus.get(id)).and_then(|g| g.util).unwrap_or(0.0);
                headers.push((SortCol::GpuN(i), format!("GPU {i}"), format!("{u:.0}%")));
                headers.push((SortCol::GpuMemN(i), format!("GPU {i} mem"), String::new()));
            }
        } else if self.has_gpu {
            headers.push((SortCol::Gpu, "GPU".into(), format!("{gpu_util:.0}%")));
            headers.push((SortCol::GpuMem, "GPU memory".into(), String::new()));
        }
        let frame_fill = ui.visuals().extreme_bg_color;
        let border = ui.visuals().widgets.noninteractive.bg_stroke;
        egui::Frame::new()
            .fill(frame_fill)
            .stroke(border)
            .corner_radius(12)
            .outer_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 12 })
            .inner_margin(egui::Margin::symmetric(4, 4))
            .show(ui, |ui| {
                // rows are 30 high plus the spacing between them
                let pitch = 30.0 + ui.spacing().item_spacing.y;
                let mut table = TableBuilder::new(ui);
                if let Some(n) = scroll_to {
                    table = table.scroll_to_row(n, None);
                } else if let Some(d) = moved.filter(|d| *d != 0.0) {
                    // the scroll area clamps it to the list's length
                    table = table.vertical_scroll_offset((self.scroll_y + d * pitch).max(0.0));
                }
                table = table
                    .id_salt("apps-table")
                    .striped(false)
                    .resizable(true)
                    .sense(Sense::click())
                    .auto_shrink([false, false])
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::remainder().at_least(220.0).clip(true))
                    .column(Column::initial(80.0).at_least(50.0));
                for _ in 2..headers.len() {
                    table = table.column(Column::initial(105.0).at_least(60.0));
                }
                let mut toggle: Option<String> = None;
                let mut select: Option<String> = None;
                let mut open: Option<String> = None;
                let mut action: Option<&'static str> = None;
                let mut scope_into: Option<String> = None;
                let scroll = table
                    .header(40.0, |mut row| {
                        for (i, (col, title, extra)) in headers.iter().enumerate() {
                            row.col(|ui| {
                                let arrow = if self.sort == *col { if self.descending { " ▼" } else { " ▲" } } else { "" };
                                let layout = if i >= 1 { Layout::right_to_left(Align::Center) } else { Layout::left_to_right(Align::Center) };
                                ui.with_layout(layout, |ui| {
                                    let text = if extra.is_empty() { format!("{title}{arrow}") } else { format!("{extra}\n{title}{arrow}") };
                                    let r = ui.add(egui::Label::new(RichText::new(text).size(12.5).color(dim(ui))).sense(Sense::click()));
                                    if r.clicked() {
                                        if self.sort == *col {
                                            self.descending = !self.descending;
                                        } else {
                                            self.sort = *col;
                                            self.descending = !matches!(col, SortCol::Name | SortCol::Pid);
                                        }
                                    }
                                });
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(30.0, flat.len(), |mut row| {
                            let f = &flat[row.index()];
                            row.set_selected(self.selected.as_deref() == Some(f.key.as_str()));
                            row.col(|ui| {
                                ui.add_space(f.depth as f32 * 18.0);
                                if f.has_children {
                                    let open_now = self.is_open(&f.key) || !filter.is_empty();
                                    let c = dim(ui);
                                    let r = icons::small(ui, if open_now { Icon::ChevronDown } else { Icon::ChevronRight }, c);
                                    if r.clicked() {
                                        toggle = Some(f.key.clone());
                                    }
                                } else {
                                    ui.add_space(18.0);
                                }
                                match f.kind {
                                    Kind::Group => {
                                        ui.label(RichText::new(&f.name).font(FontId::new(14.5, bold())));
                                    }
                                    _ => {
                                        match &f.icon {
                                            // an action on this row is running
                                            _ if ctx.pending.is_busy(&f.key)
                                                || f.service.as_ref().is_some_and(|s| ctx.pending.is_busy(&format!("svc:{}", s.unit))) =>
                                            {
                                                ui.add(egui::Spinner::new().size(18.0));
                                            }
                                            Some(path) => {
                                                ui.add(egui::Image::new(format!("file://{path}")).fit_to_exact_size(Vec2::splat(18.0)));
                                            }
                                            None => {
                                                let g = if f.key.starts_with("c-") {
                                                    Icon::Container
                                                } else if f.kind == Kind::App {
                                                    Icon::App
                                                } else {
                                                    Icon::Gear
                                                };
                                                let c = dim(ui);
                                                icons::show(ui, g, 18.0, c);
                                            }
                                        }
                                        ui.add(egui::Label::new(&f.name).truncate());
                                        if !f.note.is_empty() {
                                            let c = dim(ui);
                                            let r = ui.add(egui::Label::new(RichText::new(&f.note).size(12.5).color(c)).truncate());
                                            if let Some(tip) = &f.tip {
                                                r.on_hover_text(tip);
                                            }
                                        }
                                    }
                                }
                            });
                            let num = |row: &mut egui_extras::TableRow, text: String| {
                                row.col(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(text));
                                });
                            };
                            let group = f.kind == Kind::Group;
                            num(&mut row, if f.kind == Kind::Proc { f.pid.to_string() } else { String::new() });
                            num(&mut row, if group { String::new() } else { format!("{:.1}%", f.cpu) });
                            num(&mut row, if group { String::new() } else { fmt_bytes(f.mem) });
                            num(&mut row, if group { String::new() } else { fmt_rate(f.disk) });
                            if split {
                                for i in 0..self.gpu_names.len() {
                                    let (u, m) = f.per_gpu.get(i).copied().unwrap_or((0.0, 0.0));
                                    num(&mut row, if group { String::new() } else { format!("{u:.0}%") });
                                    num(&mut row, if group { String::new() } else { fmt_bytes(m) });
                                }
                            } else if self.has_gpu {
                                num(&mut row, if group { String::new() } else { format!("{:.0}%", f.gpu) });
                                num(&mut row, if group { String::new() } else { fmt_bytes(f.gpu_mem) });
                            }
                            let resp = row.response();
                            if resp.hovered() {
                                hovered_row = Some(f.key.clone());
                                // list rows keep the normal arrow, like a file manager's
                                resp.ctx.set_cursor_icon(egui::CursorIcon::Default);
                            }
                            if resp.clicked() {
                                select = Some(f.key.clone());
                            }
                            if resp.double_clicked() {
                                if f.has_children {
                                    toggle = Some(f.key.clone());
                                } else if !group {
                                    open = Some(f.key.clone());
                                }
                            }
                            if !group {
                                resp.context_menu(|ui| {
                                    menu_row = Some(f.key.clone());
                                    select = Some(f.key.clone());
                                    for (label, what) in [("Stop", "stop"), ("Force stop", "kill"), ("Suspend / Continue", "suspend")] {
                                        if ui.button(label).clicked() {
                                            action = Some(what);
                                            ui.close();
                                        }
                                    }
                                    ui.menu_button("Send signal", |ui| {
                                        for (label, what) in [("Interrupt (SIGINT)", "int"), ("Hang up (SIGHUP)", "hup"), ("User 1 (SIGUSR1)", "usr1"), ("User 2 (SIGUSR2)", "usr2")] {
                                            if ui.button(label).clicked() {
                                                action = Some(what);
                                                ui.close();
                                            }
                                        }
                                    });
                                    if ui.button("Details").clicked() {
                                        open = Some(f.key.clone());
                                        ui.close();
                                    }
                                    let here = self.scope.as_ref().is_some_and(|(k, _)| *k == f.key);
                                    if f.has_children && !here {
                                        ui.separator();
                                        if ui.button("Scope into").on_hover_text("Show only this and what is below it").clicked() {
                                            scope_into = Some(f.key.clone());
                                            ui.close();
                                        }
                                    }
                                });
                            }
                        });
                    });
                self.scroll_y = scroll.state.clamped_offset().y;
                if let Some(k) = toggle {
                    self.set_open(&k, !self.is_open(&k));
                }
                if let Some(k) = scope_into {
                    self.enter_scope(&k);
                }
                if let Some(k) = select {
                    self.selected = Some(k);
                }
                if let Some(k) = open {
                    self.selected = Some(k.clone());
                    self.details = Some(k);
                }
                if let Some(a) = action {
                    self.act(a, ctx);
                }
            });
        // the row with its menu open, else the one under the pointer, stays put next frame
        self.pin = if (self.sort, self.descending) == sort_before { menu_row.or(hovered_row) } else { None }
            .and_then(|k| flat.iter().position(|f| f.key == k).map(|i| (k, i)));
    }

    pub fn dialogs(&mut self, ectx: &egui::Context, ctx: &Ctx) {
        if let Some(target) = self.confirm_kill.clone() {
            let name = &target.name;
            let r = egui::Modal::new(egui::Id::unique("confirm-kill")).show(ectx, |ui| {
                ui.set_width(360.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(format!("Force stop {name}?")).font(FontId::new(18.0, heavy())));
                    ui.add_space(4.0);
                    ui.label("Unsaved work in it will be lost.");
                    ui.add_space(12.0);
                });
                let mut res = None;
                ui.columns(2, |c| {
                    if c[0].add_sized(Vec2::new(c[0].available_width(), 34.0), egui::Button::new("Cancel")).clicked() {
                        res = Some(false);
                    }
                    let b = egui::Button::new(RichText::new("Force stop").color(egui::Color32::WHITE)).fill(egui::Color32::from_rgb(192, 28, 40));
                    if c[1].add_sized(Vec2::new(c[1].available_width(), 34.0), b).clicked() {
                        res = Some(true);
                    }
                });
                res
            });
            match r.inner {
                Some(true) => {
                    send(target, libc::SIGKILL, ctx);
                    self.confirm_kill = None;
                }
                Some(false) => self.confirm_kill = None,
                None if r.should_close() => self.confirm_kill = None,
                None => {}
            }
        }
        if let Some(key) = self.details.clone() {
            let Some(n) = self.find(&key).cloned() else {
                self.details = None;
                return;
            };
            let r = egui::Modal::new(egui::Id::unique("proc-details")).show(ectx, |ui| {
                ui.set_width(560.0);
                ui.horizontal(|ui| {
                    if let Some(path) = &n.icon {
                        ui.add(egui::Image::new(format!("file://{path}")).fit_to_exact_size(Vec2::splat(32.0)));
                    }
                    ui.label(RichText::new(&n.name).font(FontId::new(20.0, heavy())));
                });
                ui.add_space(8.0);
                let mut rows: Vec<(&str, String)> = vec![
                    ("CPU", format!("{:.1}%", n.cpu)),
                    ("Memory", fmt_bytes(n.mem)),
                    ("Disk", fmt_rate(n.disk)),
                ];
                let gpu_rows: Vec<(String, String)> = n
                    .per_gpu
                    .iter()
                    .enumerate()
                    .filter(|(_, (u, m))| *u > 0.0 || *m > 0.0)
                    .map(|(i, (u, m))| {
                        let name = self.gpu_names.get(i).cloned().unwrap_or_default();
                        (format!("GPU {i} ({name})"), format!("{u:.0}%  ·  {}", fmt_bytes(*m)))
                    })
                    .collect();
                if n.service.is_none() && n.proc.is_none() && !n.note.is_empty() {
                    rows.push(("About", n.tip.clone().unwrap_or_else(|| n.note.clone())));
                }
                if let Some(svc) = &n.service {
                    rows.push(("Service", svc.unit.clone()));
                    if !svc.description.is_empty() && svc.description != svc.unit {
                        rows.push(("Description", svc.description.clone()));
                    }
                    if let Some(u) = &svc.user {
                        rows.push(("Run by", format!("the systemd of {u}")));
                    }
                }
                if let Some(p) = &n.proc {
                    rows.push(("Process ID", p.pid.to_string()));
                    rows.push(("Parent process ID", p.ppid.to_string()));
                    rows.push(("User", p.user.clone()));
                    rows.push(("State", state_name(p.state).into()));
                    rows.push(("Threads", p.threads.to_string()));
                    rows.push(("Running for", crate::util::fmt_duration(now_epoch() - p.started)));
                    rows.push(("Program", p.exe.to_string()));
                    rows.push(("Command line", p.cmd.to_string()));
                    if let Some(unit) = &p.service {
                        let by = if p.container.is_some() {
                            " (inside the container)"
                        } else if p.user_scope {
                            " (user service)"
                        } else {
                            ""
                        };
                        rows.push(("Service", format!("{unit}{by}")));
                    }
                    rows.push(("Control group", p.cgroup.to_string()));
                } else {
                    rows.push(("Processes", n.pids.len().to_string()));
                    let mut ids = n.pids.clone();
                    ids.sort();
                    rows.push(("Process IDs", ids.iter().take(40).map(|p| p.to_string()).collect::<Vec<_>>().join(", ")));
                }
                egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                    egui::Grid::new("pd").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                        for (k, v) in &gpu_rows {
                            ui.label(RichText::new(k).color(dim(ui)));
                            ui.add(egui::Label::new(v).wrap());
                            ui.end_row();
                        }
                        for (k, v) in rows {
                            ui.label(RichText::new(k).color(dim(ui)));
                            ui.add(egui::Label::new(v).wrap());
                            ui.end_row();
                        }
                    });
                });
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.button("Close").clicked()).inner
            });
            if r.inner || r.should_close() {
                self.details = None;
            }
        }
    }
}

/// Stops or signals `t` in the background; asks for a password when it needs root.
fn send(t: actions::Target, sig: i32, ctx: &Ctx) {
    let shared = ctx.shared.clone();
    let wake = ctx.waker();
    actions::act(t, sig, &ctx.pending, ctx.tx.clone(), move || {
        // refresh the list right away so the change shows
        shared.poke.store(true, std::sync::atomic::Ordering::Relaxed);
        wake();
    });
}

/// Whether the container scope in `cgroup` (…/docker-<id>.scope/…) is frozen, i.e. paused.
fn cgroup_frozen(cgroup: &str) -> bool {
    let mut path = String::from("/sys/fs/cgroup");
    for part in cgroup.split('/').filter(|p| !p.is_empty()) {
        path.push('/');
        path.push_str(part);
        if part.ends_with(".scope") && (part.starts_with("docker-") || part.starts_with("libpod-")) && !part.starts_with("libpod-conmon-") {
            return crate::util::read(&format!("{path}/cgroup.freeze")).as_deref() == Some("1");
        }
    }
    false
}

fn state_name(c: char) -> &'static str {
    match c {
        'R' => "Running",
        'S' => "Sleeping",
        'D' => "Waiting for disk",
        'T' | 't' => "Suspended",
        'Z' => "Zombie",
        'I' => "Idle",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn proc(pid: i32, ppid: i32, name: &str) -> Proc {
        Proc { pid, ppid, name: name.into(), per_gpu: vec![], ..Default::default() }
    }

    /// the names of the groups, apps and processes above `pid`, outermost first
    fn path_to(nodes: &[Node], pid: i32) -> Option<Vec<String>> {
        for n in nodes {
            if n.kind == Kind::Proc && n.pid == pid {
                return Some(vec![]);
            }
            if let Some(mut path) = path_to(&n.children, pid) {
                path.insert(0, n.name.clone());
                return Some(path);
            }
        }
        None
    }

    impl Apps {
        fn find_pid(&self, pid: i32) -> String {
            fn f(nodes: &[Node], pid: i32) -> Option<String> {
                nodes.iter().find_map(|n| if n.kind == Kind::Proc && n.pid == pid { Some(n.key.clone()) } else { f(&n.children, pid) })
            }
            f(&self.roots, pid).unwrap()
        }
    }

    #[test]
    fn what_an_app_started_belongs_to_it() {
        let mut editor = proc(100, 10, "editor");
        editor.appimage = Some(Arc::from("/tmp/.mount_editor"));
        let mut boxed = proc(300, 10, "conmon");
        boxed.container = Some(("Podman", Arc::from("abc")));
        let procs = vec![
            proc(1, 0, "systemd"),
            proc(10, 1, "systemd"), // the user's own
            editor,
            proc(101, 100, "agent"),   // started by the app, but moved to a cgroup of its own
            proc(102, 101, "bash"),    // and what that one started
            proc(200, 10, "daemon"),   // started by nobody's app
            proc(201, 200, "worker"),
            boxed,
            proc(301, 300, "outside"), // its parent is in a container, itself it isn't
        ];
        let mut apps = Apps::new(vec![]);
        apps.ingest(&Snapshot { procs, ..Default::default() });
        let path = |pid| path_to(&apps.roots, pid).unwrap().join(" > ");
        assert_eq!(path(100), "AppImages > editor");
        assert_eq!(path(101), "AppImages > editor > editor");
        assert_eq!(path(102), "AppImages > editor > editor > agent");
        assert_eq!(path(200), "Processes");
        assert_eq!(path(201), "Processes > daemon");
        assert_eq!(path(301), "Processes");
        let app = apps.roots.iter().flat_map(|g| &g.children).find(|n| n.name == "editor").unwrap();
        assert_eq!(app.pids, vec![100, 101, 102]);
    }

    #[test]
    fn a_program_that_moved_itself_out_stays_with_the_app_that_started_it() {
        // like Electron: the AppImage's program moves into a scope named after itself;
        // its zygote, started before that, is still in the AppImage's cgroup
        let mut main = proc(500, 10, "t3code");
        main.app_unit = Some(Arc::from("app-zz.no.such.App-500.scope"));
        let mut zygote = proc(501, 500, "zygote");
        zygote.appimage = Some(Arc::from("/tmp/.mount_t3"));
        // a helper that the program started after moving: in the program's scope
        let mut helper = proc(502, 500, "node");
        helper.app_unit = main.app_unit.clone();
        // a program another program opened (a file manager opening an editor): its
        // scope is its own, and its children are in it, so it stays where it is
        let mut opened = proc(600, 10, "editor");
        opened.app_unit = Some(Arc::from("app-zz.no.such.Editor-600.scope"));
        let mut opened_kid = proc(601, 600, "worker");
        opened_kid.app_unit = opened.app_unit.clone();
        let procs = vec![proc(1, 0, "systemd"), proc(10, 1, "systemd"), main, zygote, helper, opened, opened_kid];
        let mut apps = Apps::new(vec![]);
        apps.ingest(&Snapshot { procs, ..Default::default() });
        let path = |pid| path_to(&apps.roots, pid).unwrap().join(" > ");
        assert_eq!(path(500), "AppImages > t3code");
        assert_eq!(path(501), "AppImages > t3code > t3code");
        assert_eq!(path(502), "AppImages > t3code > t3code");
        assert!(!path(600).starts_with("AppImages"), "{}", path(600));
        assert_eq!(path(601), format!("{} > editor", path(600)));
    }

    #[test]
    fn services_are_grouped() {
        let mut daemon = proc(20, 1, "dockerd");
        daemon.service = Some(Arc::from("docker.service"));
        daemon.cgroup = Arc::from("/system.slice/docker.service");
        let mut kid = proc(21, 20, "docker-proxy");
        kid.service = daemon.service.clone();
        kid.cgroup = daemon.cgroup.clone();
        let me = unsafe { libc::getuid() };
        let mut audio = proc(30, 10, "pipewire");
        audio.service = Some(Arc::from("pipewire.service"));
        audio.cgroup = Arc::from(format!("/user.slice/user-{me}.slice/user@{me}.service/session.slice/pipewire.service").as_str());
        let mut other = proc(31, 11, "pipewire");
        other.service = audio.service.clone();
        other.user = "someone".into();
        other.cgroup = Arc::from("/user.slice/user-99999.slice/user@99999.service/session.slice/pipewire.service");
        let mut inside = proc(40, 1, "journald");
        inside.service = Some(Arc::from("systemd-journald.service"));
        inside.container = Some(("Podman", Arc::from("abc")));
        let procs = vec![proc(1, 0, "systemd"), proc(10, 1, "systemd"), proc(11, 1, "systemd"), daemon, kid, audio, other, inside];
        let mut apps = Apps::new(vec![]);
        apps.ingest(&Snapshot { procs, ..Default::default() });
        let path = |pid| path_to(&apps.roots, pid).unwrap().join(" > ");
        assert_eq!(path(20), "System services > docker.service");
        assert_eq!(path(21), "System services > docker.service > dockerd");
        assert_eq!(path(30), "User services > pipewire.service");
        assert_eq!(path(31), "User services > pipewire.service");
        assert_eq!(path(40), "Containers > abc");
        assert_eq!(path(10), "Processes");
        let users = &apps.roots.iter().find(|g| g.key == "user-services").unwrap().children;
        assert_eq!(users.len(), 2, "one row per user's systemd");
        let theirs = users.iter().find_map(|n| n.service.as_ref().filter(|s| !s.mine)).unwrap();
        assert_eq!(theirs.note(), "of someone");
        assert!(!theirs.stoppable());
        assert_eq!(service_label("dbus-:1.3-org.kde.kwalletd6@0.service"), "D-Bus: org.kde.kwalletd6");
        assert_eq!(service_label("pipewire.service"), "pipewire.service");
        assert_eq!(fmt_age(30.0), "0 min");
        assert_eq!(fmt_age(3.0 * 3600.0), "3 h");
        assert_eq!(fmt_age(86400.0), "1 day");
        assert_eq!(fmt_age(23.0 * 86400.0), "3 weeks");
    }

    #[test]
    fn scoping_shows_only_a_subtree_all_open() {
        let procs = vec![
            proc(1, 0, "systemd"),
            proc(200, 1, "daemon"),
            proc(201, 200, "worker"),
            proc(202, 201, "helper"),
            proc(300, 1, "other"),
        ];
        let mut apps = Apps::new(vec![]);
        apps.ingest(&Snapshot { procs, ..Default::default() });
        let key = apps.find_pid(200);
        apps.enter_scope(&key);
        let names = |apps: &Apps, q: &str| apps.flatten(q).iter().map(|f| format!("{}{}", " ".repeat(f.depth), f.name)).collect::<Vec<_>>();
        assert_eq!(names(&apps, ""), ["daemon", " worker", "  helper"]);
        assert_eq!(names(&apps, "helper"), ["daemon", " worker", "  helper"]);
        // closing a row while scoped leaves the whole list's open rows alone
        let worker = apps.find_pid(201);
        apps.set_open(&worker, false);
        assert_eq!(names(&apps, ""), ["daemon", " worker"]);
        assert!(!apps.expanded.contains(&worker));
        apps.leave_scope();
        let all = names(&apps, "");
        assert!(all.contains(&" daemon".to_string()) && all.contains(&" other".to_string()), "{all:?}");
        // back in the whole list, the scoped row is shown and selected
        assert_eq!(apps.selected.as_deref(), Some(key.as_str()));
    }

    /// Where this test's own process is shown: `cargo test -- --ignored --nocapture where_am_i`.
    /// Started from a terminal or an editor, it should be inside that app.
    #[test]
    #[ignore]
    fn where_am_i() {
        let shared = crate::sys::start(Arc::new(crate::sys::load_static()), || {}, 500);
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let snap = crate::sys::lock(&shared.latest).clone().expect("snapshot");
        shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut apps = Apps::new(vec![]);
        apps.ingest(&snap);
        println!("this test: {}", path_to(&apps.roots, std::process::id() as i32).unwrap().join(" > "));
    }
}
