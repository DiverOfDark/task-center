//! The Performance tab: a device list on the left, one detail page per device.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Galley, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui,
    Vec2, text::LayoutJob,
};

use crate::graph::{self, GraphStyle, History, Series, colors};
use crate::sys::{Snapshot, StaticInfo};
use crate::util::{fmt_bits, fmt_bytes, fmt_duration, fmt_freq, fmt_pct, fmt_rate};
use crate::{bold, dim, heavy};

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Cpu,
    Memory,
    Disk(String),
    Net(String),
    Gpu(usize),
    Fan { id: String, label: String, chip: String },
    Battery,
}

#[derive(Clone, Debug)]
struct Dev {
    key: String,
    title: String,
    kind: Kind,
    color: Color32,
}

pub struct Perf {
    pub sidebar: bool,
    selected: String,
    cpu_overall: bool,
    hist: HashMap<String, History>,
    /// 0..1: how far we are between the last sample and the next one
    /// where the graphs are between two samples
    pub scroll: graph::Scroll,
    devs: Vec<Dev>,
    /// SMART health read with smartctl, for systems without UDisks
    pub smart: HashMap<String, crate::health::DiskHealth>,
    /// a disk whose "Read with smartctl" button was pressed; the window runs it
    pub smart_request: Option<String>,
    /// a smartctl read is running (no second click meanwhile)
    pub smart_busy: bool,
    /// the memory slots from the firmware (read once with dmidecode, then saved)
    pub slots: Option<Vec<crate::dimm::Slot>>,
    /// the "read the slots" button was pressed; the window runs it
    pub slots_request: std::cell::Cell<bool>,
    pub slots_busy: bool,
}

/// One line of the memory module list: a slot (maybe empty) and what's in it.
struct MemRow {
    name: String,
    empty: bool,
    size: u64,
    kind: String,
    maker: String,
    part: String,
    /// the speed it runs at (firmware), its standard speed, its fastest profile
    now: Option<u32>,
    rated: Option<u32>,
    profile: Option<(String, u32)>,
    temp: Option<f64>,
}

/// The firmware's slots (when read) joined with the modules' own SPD data and
/// temperatures; without the firmware's list, one row per module.
fn memory_rows(info: &StaticInfo, slots: Option<&Vec<crate::dimm::Slot>>, temps: &[(String, f64)]) -> Vec<MemRow> {
    let temp = |dev: &str| temps.iter().find(|t| t.0 == dev).map(|t| t.1);
    let from_module = |m: &crate::dimm::Module, name: String| MemRow {
        name,
        empty: false,
        size: m.size,
        kind: format!("{} {}", m.kind, m.form),
        maker: m.maker.clone(),
        part: m.part.clone(),
        now: None,
        rated: m.jedec_mts,
        profile: m.profile.clone(),
        temp: temp(&m.dev),
    };
    let Some(slots) = slots else {
        return info.modules.iter().map(|m| from_module(m, format!("Slot {}", m.position))).collect();
    };
    let mut unused: Vec<&crate::dimm::Module> = info.modules.iter().collect();
    slots
        .iter()
        .map(|s| {
            let name = if s.locator.is_empty() { s.bank.clone() } else { s.locator.clone() };
            let Some(size) = s.size else {
                return MemRow { name, empty: true, size: 0, kind: String::new(), maker: String::new(), part: String::new(), now: None, rated: None, profile: None, temp: None };
            };
            // its SPD twin: the same part number, else the next module in bus order
            let i = unused.iter().position(|m| !s.part.is_empty() && m.part == s.part).or((!unused.is_empty()).then_some(0));
            let mut row = match i.map(|i| unused.remove(i)) {
                Some(m) => from_module(m, name),
                None => MemRow {
                    name,
                    empty: false,
                    size,
                    kind: format!("{} {}", s.kind, s.form).trim().to_string(),
                    maker: s.maker.clone(),
                    part: s.part.clone(),
                    now: None,
                    rated: s.speed,
                    profile: None,
                    temp: None,
                },
            };
            row.size = size;
            row.now = s.configured;
            row
        })
        .collect()
}

/// The module list: one card per slot. Returns whether "Read slot details" was pressed.
fn modules_ui(ui: &mut Ui, rows: &[MemRow], w: f32, slots_known: bool, busy: bool) -> bool {
    let mut pressed = false;
    let card = ui.visuals().extreme_bg_color;
    let border = ui.visuals().widgets.noninteractive.bg_stroke;
    let weak = dim(ui);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Memory modules").font(FontId::new(16.0, bold())));
        if !slots_known {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space((ui.available_width() - w).max(0.0));
                if busy {
                    ui.spinner();
                } else if ui
                    .small_button("Show slots and current speed")
                    .on_hover_text("Slot names, empty slots and the speed the memory runs at come from the firmware (dmidecode). Reading it needs your password once; it's remembered.")
                    .clicked()
                {
                    pressed = true;
                }
            });
        }
    });
    ui.add_space(4.0);
    for r in rows {
        egui::Frame::new()
            .fill(card)
            .stroke(border)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(w - 26.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&r.name).font(FontId::new(14.5, bold())));
                    if r.empty {
                        ui.label(RichText::new("empty").color(weak));
                        return;
                    }
                    ui.label(RichText::new(format!("{} {}", module_size(r.size), r.kind)).color(weak));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(t) = r.temp {
                            ui.label(format!("{t:.0} °C"));
                        }
                    });
                });
                if r.empty {
                    return;
                }
                let mut speed = vec![];
                if let Some(n) = r.now {
                    speed.push(format!("runs at {n} MT/s"));
                }
                if let Some(j) = r.rated {
                    speed.push(format!("standard {j} MT/s"));
                }
                if let Some((p, s)) = &r.profile {
                    speed.push(format!("{p} {s} MT/s"));
                }
                let who = format!("{} {}", r.maker, r.part).trim().to_string();
                let line = [who, speed.join(" · ")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ");
                ui.add(egui::Label::new(RichText::new(line).size(12.5).color(weak)).wrap());
            });
        ui.add_space(6.0);
    }
    pressed
}

/// What the disk page says about a drive's health.
#[derive(Clone)]
enum HealthCard {
    Known(crate::health::DiskHealth),
    /// no data, why, and the disk to read with smartctl (when smartctl is installed)
    Unknown { why: String, disk: String, smartctl: bool, busy: bool },
}

/// What the Performance tab remembers between runs.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PerfState {
    /// the device shown (cpu, mem, disk:sda, …)
    device: Option<String>,
    cpu_overall: Option<bool>,
    sidebar: Option<bool>,
}

impl Perf {
    pub fn state(&self) -> PerfState {
        PerfState { device: Some(self.selected.clone()), cpu_overall: Some(self.cpu_overall), sidebar: Some(self.sidebar) }
    }
    pub fn restore(&mut self, s: PerfState) {
        // TASK_CENTER_DEVICE (for screenshots) wins over the remembered device
        if let Some(d) = s.device.filter(|_| std::env::var_os("TASK_CENTER_DEVICE").is_none()) {
            // a device that's gone (unplugged disk) falls back to the CPU on its own
            self.selected = d;
        }
        self.cpu_overall = s.cpu_overall.unwrap_or(self.cpu_overall);
        self.sidebar = s.sidebar.unwrap_or(self.sidebar);
    }

    /// A disk's health: from UDisks, else from an earlier smartctl read.
    fn disk_health(&self, s: &Snapshot, disk: &str) -> Option<crate::health::DiskHealth> {
        s.health.disks.get(disk).or_else(|| self.smart.get(disk)).cloned()
    }

    pub fn new(info: &StaticInfo) -> Self {
        let mut devs = vec![
            Dev { key: "cpu".into(), title: "CPU".into(), kind: Kind::Cpu, color: colors::CPU },
            Dev { key: "mem".into(), title: "Memory".into(), kind: Kind::Memory, color: colors::MEMORY },
        ];
        for (i, d) in info.disks.iter().enumerate() {
            devs.push(Dev { key: format!("disk:{}", d.name), title: format!("Disk {i} ({})", d.name), kind: Kind::Disk(d.name.clone()), color: colors::DISK });
        }
        for n in &info.nics {
            devs.push(Dev { key: format!("net:{}", n.name), title: format!("{} ({})", n.kind, n.name), kind: Kind::Net(n.name.clone()), color: colors::NET });
        }
        for (i, g) in info.gpus.iter().enumerate() {
            devs.push(Dev { key: format!("gpu:{}", g.id), title: format!("GPU {i}"), kind: Kind::Gpu(i), color: colors::GPU });
        }
        let selected = std::env::var("TASK_CENTER_DEVICE").unwrap_or("cpu".into());
        Perf {
            sidebar: true,
            selected,
            cpu_overall: false,
            hist: HashMap::new(),
            scroll: graph::Scroll { pos: 0.0, phase: 0.0 },
            devs,
            smart: HashMap::new(),
            smart_request: None,
            smart_busy: false,
            slots: crate::dimm::load_slots(&info.modules),
            slots_request: std::cell::Cell::new(false),
            slots_busy: false,
        }
    }

    /// Rebuilds the device list after a disk or network card was plugged in or removed,
    /// keeping fans, battery and the graphs' history.
    pub fn sync(&mut self, info: &StaticInfo) {
        let extra: Vec<Dev> = self.devs.iter().filter(|d| matches!(d.kind, Kind::Fan { .. } | Kind::Battery)).cloned().collect();
        let fresh = Perf::new(info);
        self.devs = fresh.devs;
        self.devs.extend(extra);
        if !self.devs.iter().any(|d| d.key == self.selected) {
            self.selected = "cpu".into();
        }
    }

    pub fn device_keys(&self) -> Vec<String> {
        self.devs.iter().map(|d| d.key.clone()).collect()
    }

    fn t(&self) -> graph::Scroll {
        self.scroll
    }

    fn h(&self, key: &str) -> &History {
        static EMPTY: std::sync::OnceLock<History> = std::sync::OnceLock::new();
        self.hist.get(key).unwrap_or_else(|| EMPTY.get_or_init(History::default))
    }

    fn push(&mut self, key: String, v: f64) {
        self.hist.entry(key).or_default().push(v);
    }

    pub fn ingest(&mut self, s: &Snapshot) {
        self.push("cpu".into(), s.cpu.total);
        for (i, v) in s.cpu.per.iter().enumerate() {
            self.push(format!("cpu{i}"), *v);
        }
        self.push("mem".into(), s.mem.used);
        self.push("swap".into(), s.mem.swap_used);
        for (name, d) in &s.disks {
            self.push(format!("disk:{name}"), d.busy);
            self.push(format!("disk:{name}:r"), d.read);
            self.push(format!("disk:{name}:w"), d.write);
        }
        for (name, n) in &s.nets {
            self.push(format!("net:{name}"), n.rx);
            self.push(format!("net:{name}:tx"), n.tx);
        }
        for (id, g) in &s.gpus {
            self.push(format!("gpu:{id}"), g.util.unwrap_or(0.0));
            self.push(format!("gpu:{id}:vram"), g.mem_used.unwrap_or(0.0));
            self.push(format!("gpu:{id}:enc"), g.enc.unwrap_or(0.0));
            self.push(format!("gpu:{id}:dec"), g.dec.unwrap_or(0.0));
        }
        for f in &s.fans {
            let key = format!("fan:{}", f.id);
            if !self.devs.iter().any(|d| d.key == key) {
                self.devs.push(Dev {
                    key: key.clone(),
                    title: f.label.clone(),
                    kind: Kind::Fan { id: f.id.clone(), label: f.label.clone(), chip: f.chip.clone() },
                    color: colors::FAN,
                });
            }
            if let Some(d) = f.duty() {
                self.push(format!("{key}:duty"), d);
            }
            self.push(key, f.rpm);
        }
        if let Some(b) = &s.battery {
            if !self.devs.iter().any(|d| d.key == "battery") {
                self.devs.push(Dev { key: "battery".into(), title: "Battery".into(), kind: Kind::Battery, color: colors::BATTERY });
            }
            self.push("battery".into(), b.percent);
        }
    }

    // ------------------------------------------------------------ the list
    fn row_lines(&self, d: &Dev, s: &Snapshot, info: &StaticInfo) -> (String, String) {
        match &d.kind {
            Kind::Cpu => {
                let t = s.cpu.temp.map(|t| format!(" ({t:.0} °C)")).unwrap_or_default();
                (info.cpu.model.clone(), format!("{} {}{t}", fmt_pct(s.cpu.total), fmt_freq(s.cpu.freq_mhz)))
            }
            Kind::Memory => {
                let pct = if s.mem.total > 0.0 { s.mem.used / s.mem.total * 100.0 } else { 0.0 };
                let t = hottest(&s.mem.module_temps).map(|t| format!(" ({t:.0} °C)")).unwrap_or_default();
                (format!("{} / {}", fmt_bytes(s.mem.used), fmt_bytes(s.mem.total)), format!("{}{t}", fmt_pct(pct)))
            }
            Kind::Disk(name) => {
                let Some(di) = info.disks.iter().find(|x| &x.name == name) else { return ("Removed".into(), String::new()) };
                let x = s.disks.get(&di.name);
                let busy = x.map(|x| x.busy).unwrap_or(0.0);
                let health = self.disk_health(s, &di.name);
                let t = x.and_then(|x| x.temp).or(health.as_ref().and_then(|h| h.temp)).map(|t| format!(" ({t:.0} °C)")).unwrap_or_default();
                let h = health.map(|h| format!(" · {}", h.label())).unwrap_or_default();
                (format!("{} · {}", di.kind, di.model), format!("{}{t}{h}", fmt_pct(busy)))
            }
            Kind::Net(name) => {
                let Some(n) = info.nics.iter().find(|x| &x.name == name) else { return ("Removed".into(), String::new()) };
                let ns = s.nets.get(&n.name).cloned().unwrap_or_default();
                (n.name.clone(), format!("R: {}  S: {}", fmt_bits(ns.rx), fmt_bits(ns.tx)))
            }
            Kind::Gpu(i) => {
                let g = &info.gpus[*i];
                let gs = s.gpus.get(&g.id).cloned().unwrap_or_default();
                let t = gs.temp.map(|t| format!(" ({t:.0} °C)")).unwrap_or_default();
                (g.name.clone(), format!("{}{t}", fmt_pct(gs.util.unwrap_or(0.0))))
            }
            Kind::Fan { id, chip, .. } => {
                let fan = s.fans.iter().find(|f| &f.id == id);
                let rpm = fan.map(|f| f.rpm).unwrap_or(0.0);
                let duty = fan.and_then(|f| f.duty()).map(|d| format!(" · {d:.0}%")).unwrap_or_default();
                (format!("Fan · {chip}"), format!("{rpm:.0} RPM{duty}"))
            }
            Kind::Battery => {
                let b = s.battery.clone();
                (b.as_ref().map(|b| b.status.clone()).unwrap_or_default(), fmt_pct(b.map(|b| b.percent).unwrap_or(0.0)))
            }
        }
    }

    fn mini_max(&self, d: &Dev, s: &Snapshot) -> (f64, Vec<Series<'_>>) {
        match &d.kind {
            Kind::Memory => (s.mem.total, vec![Series { data: self.h("mem"), color: d.color, dashed: false }]),
            Kind::Net(_) => {
                let rx = self.h(&d.key);
                let tx = self.h(&format!("{}:tx", d.key));
                let series = vec![
                    Series { data: rx, color: d.color, dashed: false },
                    Series { data: tx, color: d.color, dashed: true },
                ];
                (graph::nice_max(&series, 128.0 * 1024.0), series)
            }
            Kind::Fan { .. } => {
                let series = vec![Series { data: self.h(&d.key), color: d.color, dashed: false }];
                (graph::nice_max(&series, 1000.0), series)
            }
            _ => (100.0, vec![Series { data: self.h(&d.key), color: d.color, dashed: false }]),
        }
    }

    fn sidebar_ui(&mut self, ui: &mut Ui, s: &Snapshot, info: &StaticInfo) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(6.0);
            let devs = self.devs.clone();
            for d in &devs {
                let w = ui.available_width();
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 68.0), Sense::click());
                let selected = self.selected == d.key;
                if selected || resp.hovered() {
                    let fill = if selected { ui.visuals().widgets.active.weak_bg_fill } else { ui.visuals().widgets.inactive.weak_bg_fill };
                    ui.painter().rect_filled(rect.shrink2(Vec2::new(6.0, 2.0)), CornerRadius::same(8), fill);
                }
                let g = Rect::from_min_size(rect.min + Vec2::new(16.0, 10.0), Vec2::new(72.0, 48.0));
                let (max, series) = self.mini_max(d, s);
                let max = graph::smooth_max(ui, ("mini", &d.key), max);
                graph::paint(ui, g, &series, max, &GraphStyle { grid: false, radius: 4, ..Default::default() }, self.t());
                let tx = g.right() + 12.0;
                let tw = rect.right() - tx - 10.0;
                let (l1, l2) = self.row_lines(d, s, info);
                let fg = ui.visuals().text_color();
                let weak = dim(ui);
                let rows = [
                    (d.title.as_str(), FontId::new(15.0, bold()), fg, rect.top() + 9.0),
                    (l1.as_str(), FontId::proportional(13.0), weak, rect.top() + 29.0),
                    (l2.as_str(), FontId::proportional(13.0), weak, rect.top() + 46.0),
                ];
                for (text, font, color, y) in rows {
                    let galley = elided(ui, text, font, color, tw);
                    ui.painter().galley(Pos2::new(tx, y), galley, color);
                }
                if resp.clicked() {
                    self.selected = d.key.clone();
                }
            }
        });
    }

    // ------------------------------------------------------------ the page
    pub fn ui(&mut self, ui: &mut Ui, s: &Arc<Snapshot>, info: &StaticInfo) {
        if self.sidebar {
            let side_fill = if ui.visuals().dark_mode { Color32::from_rgb(46, 46, 50) } else { Color32::from_rgb(235, 235, 237) };
            egui::Panel::left("devices")
                .resizable(false)
                .exact_size(if ui.available_width() < 700.0 { 220.0 } else { 290.0 })
                .frame(egui::Frame::new().fill(side_fill))
                .show(ui, |ui| self.sidebar_ui(ui, s, info));
        }
        let Some(dev) = self.devs.iter().find(|d| d.key == self.selected).cloned() else {
            self.selected = "cpu".into();
            return;
        };
        egui::Frame::new().inner_margin(egui::Margin { left: 20, right: 20, top: 14, bottom: 16 }).show(ui, |ui| {
            let height = ui.available_height();
            let width = ui.available_width();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                self.page(ui, &dev, s, info, width, height);
            });
        });
    }

    fn page(&mut self, ui: &mut Ui, d: &Dev, s: &Snapshot, info: &StaticInfo, width: f32, height: f32) {
        let (title, subtitle) = match &d.kind {
            Kind::Cpu => ("CPU".to_string(), info.cpu.model.clone()),
            Kind::Memory => ("Memory".into(), fmt_bytes(s.mem.total)),
            Kind::Disk(name) => (
                d.title.split(" (").next().unwrap_or("Disk").into(),
                info.disks.iter().find(|x| &x.name == name).map(|x| x.model.clone()).unwrap_or_default(),
            ),
            Kind::Net(name) => (
                info.nics.iter().find(|x| &x.name == name).map(|x| x.kind.clone()).unwrap_or("Network".into()),
                name.clone(),
            ),
            Kind::Gpu(i) => (d.title.clone(), info.gpus[*i].name.clone()),
            Kind::Fan { label, .. } => ("Fan".into(), label.clone()),
            Kind::Battery => ("Battery".into(), String::new()),
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).font(FontId::new(30.0, heavy())));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(subtitle).font(FontId::new(19.0, bold())));
                if d.kind == Kind::Cpu {
                    ui.add_space(12.0);
                    if ui.selectable_label(!self.cpu_overall, "Logical processors").clicked() {
                        self.cpu_overall = false;
                    }
                    if ui.selectable_label(self.cpu_overall, "Overall").clicked() {
                        self.cpu_overall = true;
                    }
                }
            });
        });
        ui.add_space(8.0);
        let side = width > 860.0;
        let stats_w = 320.0;
        let graphs_w = if side { width - stats_w - 28.0 } else { width };
        let graphs_h = if side { (height - 70.0).max(320.0) } else { 420.0 };
        let mut stats = Stats::default();
        self.fill_stats(d, s, info, &mut stats);
        if side {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(graphs_w);
                    self.graphs(ui, d, s, info, graphs_w, graphs_h);
                });
                ui.add_space(20.0);
                ui.vertical(|ui| {
                    ui.set_width(stats_w);
                    if let Some(disk) = stats.ui(ui) {
                        self.smart_request = Some(disk);
                    }
                });
            });
        } else {
            self.graphs(ui, d, s, info, graphs_w, graphs_h);
            ui.add_space(16.0);
            if let Some(disk) = stats.ui(ui) {
                self.smart_request = Some(disk);
            }
        }
    }

    fn block(&self, ui: &mut Ui, caption: &str, right: &str, w: f32, h: f32, series: &[Series], max: f64, style: &GraphStyle) {
        ui.allocate_ui_with_layout(Vec2::new(w, 22.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_width(w);
            ui.label(RichText::new(caption).size(13.5));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new(right).size(13.5)));
        });
        let max = graph::smooth_max(ui, ("block", caption, series.first().map(|s| s.data as *const History as usize)), max);
        graph::graph(ui, Vec2::new(w, h.max(40.0)), series, max, style, self.t());
    }

    fn graphs(&self, ui: &mut Ui, d: &Dev, s: &Snapshot, info: &StaticInfo, w: f32, h: f32) {
        let st = GraphStyle::default();
        match &d.kind {
            Kind::Cpu => {
                if self.cpu_overall {
                    self.block(ui, "% Utilization over 1 minute", "100%", w, h - 26.0, &one(self.h("cpu"), d.color), 100.0, &st);
                } else {
                    let n = info.cpu.threads.max(1);
                    let mut cols = ((n as f32 * 1.6).sqrt().ceil() as usize).max(1);
                    if w < 600.0 {
                        cols = ((n as f32).sqrt().ceil() as usize).max(1);
                    }
                    let rows = n.div_ceil(cols);
                    let gap = 6.0;
                    let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
                    let ch = ((h - 26.0 - gap * (rows as f32 - 1.0)) / rows as f32).max(36.0);
                    ui.allocate_ui_with_layout(Vec2::new(w, 22.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_width(w);
                        ui.label(RichText::new("% Utilization over 1 minute").size(13.5));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new("100%").size(13.5)));
                    });
                    let (area, _) = ui.allocate_exact_size(Vec2::new(w, rows as f32 * (ch + gap) - gap), Sense::hover());
                    let small = GraphStyle { rows: 5, cols: 8, radius: 4, grid: true };
                    for i in 0..n {
                        let (r, c) = (i / cols, i % cols);
                        let rect = Rect::from_min_size(
                            area.min + Vec2::new(c as f32 * (cw + gap), r as f32 * (ch + gap)),
                            Vec2::new(cw, ch),
                        );
                        let key = format!("cpu{i}");
                        graph::paint(ui, rect, &one(self.h(&key), d.color), 100.0, &small, self.t());
                        let resp = ui.interact(rect, ui.scope_id().with(&key), Sense::hover());
                        resp.on_hover_text(format!("CPU {i}: {}", fmt_pct(s.cpu.per.get(i).copied().unwrap_or(0.0))));
                    }
                }
            }
            Kind::Memory => {
                let swap = s.mem.swap_total > 0.0;
                let rows = memory_rows(info, self.slots.as_ref(), &s.mem.module_temps);
                let extra = if s.mem.zram.is_empty() && s.mem.swaps.len() < 2 && s.mem.zswap.is_none() {
                    0.0
                } else {
                    // section title + one card per zram device + swap list
                    60.0 + s.mem.zram.len() as f32 * 78.0 + if s.mem.zswap.is_some() { 56.0 } else { 0.0 } + 40.0 + s.mem.swaps.len() as f32 * 26.0
                };
                let modules_h = if rows.is_empty() { 0.0 } else { 50.0 + rows.iter().map(|r| if r.empty { 44.0 } else { 66.0 }).sum::<f32>() };
                let h = (h - extra - modules_h).max(360.0);
                let mh = if swap { (h - 26.0 * 3.0 - 60.0) * 0.68 } else { h - 26.0 * 2.0 - 60.0 };
                self.block(ui, "Memory usage over 1 minute", &fmt_bytes(s.mem.total), w, mh, &one(self.h("mem"), d.color), s.mem.total, &st);
                if swap {
                    ui.add_space(8.0);
                    let sh = (h - 26.0 * 3.0 - 60.0) * 0.32;
                    self.block(ui, "Swap usage over 1 minute", &fmt_bytes(s.mem.swap_total), w, sh, &one(self.h("swap"), colors::SWAP), s.mem.swap_total, &st);
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Memory composition").size(13.5));
                let t = s.mem.total.max(1.0);
                graph::bar(ui, Vec2::new(w, 44.0), d.color, &[(s.mem.used / t, 0.45), (s.mem.dirty / t, 0.3), (s.mem.cached / t, 0.15)]);
                if !rows.is_empty() {
                    ui.add_space(16.0);
                    if modules_ui(ui, &rows, w, self.slots.is_some(), self.slots_busy) {
                        self.slots_request.set(true);
                    }
                }
                if extra > 0.0 {
                    ui.add_space(16.0);
                    compression_ui(ui, &s.mem, w, d.color);
                }
            }
            Kind::Disk(name) => {
                let parts = s.disks.get(name).map(|x| x.parts.clone()).unwrap_or_default();
                let parts_h = if parts.is_empty() { 0.0 } else { 40.0 + parts.len() as f32 * 70.0 };
                let half = ((h - 26.0 * 2.0 - 12.0 - parts_h - 16.0) / 2.0).max(130.0);
                self.block(ui, "Active time", "100%", w, half, &one(self.h(&d.key), d.color), 100.0, &st);
                ui.add_space(12.0);
                let series = vec![
                    Series { data: self.h(&format!("disk:{name}:r")), color: d.color, dashed: false },
                    Series { data: self.h(&format!("disk:{name}:w")), color: colors::DISK2, dashed: true },
                ];
                let max = graph::nice_max(&series, 1024.0 * 1024.0);
                self.block(ui, "Disk transfer rate", &fmt_rate(max), w, half, &series, max, &st);
                if !parts.is_empty() {
                    ui.add_space(16.0);
                    partitions_ui(ui, &parts, w, d.color);
                }
            }
            Kind::Net(_) => {
                let series = vec![
                    Series { data: self.h(&d.key), color: d.color, dashed: false },
                    Series { data: self.h(&format!("{}:tx", d.key)), color: d.color, dashed: true },
                ];
                let max = graph::nice_max(&series, 128.0 * 1024.0);
                self.block(ui, "Throughput", &fmt_bits(max), w, h - 26.0, &series, max, &st);
            }
            Kind::Gpu(i) => {
                let id = &info.gpus[*i].id;
                let g = s.gpus.get(id).cloned().unwrap_or_default();
                let avail = h - 26.0 * 3.0 - 24.0;
                self.block(ui, "Overall utilization", "100%", w, avail * 0.45, &one(self.h(&d.key), d.color), 100.0, &st);
                ui.add_space(12.0);
                let small = GraphStyle { rows: 5, cols: 10, ..Default::default() };
                ui.horizontal_top(|ui| {
                    let hw = if g.dec.is_some() { (w - 12.0) / 2.0 } else { w };
                    ui.vertical(|ui| {
                        self.block(ui, "Video encoder", "100%", hw, avail * 0.25, &one(self.h(&format!("{}:enc", d.key)), colors::ENC), 100.0, &small);
                    });
                    if g.dec.is_some() {
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            self.block(ui, "Video decoder", "100%", hw, avail * 0.25, &one(self.h(&format!("{}:dec", d.key)), colors::DEC), 100.0, &small);
                        });
                    }
                });
                ui.add_space(12.0);
                let series = one(self.h(&format!("{}:vram", d.key)), colors::VRAM);
                // cards that don't report their memory size (Intel, some NVIDIA): scale to what was used
                let total = g.mem_total.filter(|t| *t > 0.0).unwrap_or_else(|| graph::nice_max(&series, 256.0 * 1048576.0));
                self.block(ui, "Memory usage", &fmt_bytes(total), w, avail * 0.30, &series, total, &st);
            }
            Kind::Fan { id, .. } => {
                let series = one(self.h(&d.key), d.color);
                let max = graph::nice_max(&series, 1000.0);
                let has_duty = s.fans.iter().find(|f| &f.id == id).is_some_and(|f| f.pwm.is_some());
                if has_duty {
                    // speed on top, the power it's given below
                    let gh = (h - 26.0 * 2.0 - 12.0) / 2.0;
                    self.block(ui, "Fan speed over 1 minute", &format!("{max:.0} RPM"), w, gh, &series, max, &st);
                    ui.add_space(12.0);
                    let duty = one(self.h(&format!("{}:duty", d.key)), d.color);
                    self.block(ui, "Fan power over 1 minute", "100%", w, gh, &duty, 100.0, &st);
                } else {
                    self.block(ui, "Fan speed over 1 minute", &format!("{max:.0} RPM"), w, h - 26.0, &series, max, &st);
                }
            }
            Kind::Battery => {
                self.block(ui, "Charge over 1 minute", "100%", w, h - 26.0, &one(self.h("battery"), d.color), 100.0, &st);
            }
        }
    }

    fn fill_stats(&self, d: &Dev, s: &Snapshot, info: &StaticInfo, st: &mut Stats) {
        match &d.kind {
            Kind::Cpu => {
                let c = &s.cpu;
                st.big("Utilization", fmt_pct(c.total), None);
                st.big("Speed", fmt_freq(c.freq_mhz), None);
                st.big("Processes", c.procs.to_string(), None);
                st.big("Threads", c.threads.to_string(), None);
                st.big("Up time", fmt_duration(c.uptime), None);
                st.big("Temperature", c.temp.map(|t| format!("{t:.0} °C")).unwrap_or("–".into()), None);
                let i = &info.cpu;
                st.detail("Max speed", fmt_freq(i.max_mhz));
                st.detail("Sockets", i.sockets.to_string());
                st.detail("Cores", i.cores.to_string());
                st.detail("Logical processors", i.threads.to_string());
                st.detail("Virtualization", i.virtualization.clone());
                for (k, v) in &i.caches {
                    st.detail(&format!("{k} cache"), v.clone());
                }
                st.detail("Governor", i.governor.clone());
                st.detail("Frequency driver", i.driver.clone());
                st.detail("Power preference", i.epp.clone());
            }
            Kind::Memory => {
                let m = &s.mem;
                st.big("In use", fmt_bytes(m.used), Some((d.color, false)));
                st.big("Available", fmt_bytes(m.available), None);
                st.big("Committed", fmt_bytes(m.committed), None);
                st.big("Cached", fmt_bytes(m.cached), None);
                st.big("Swap used", fmt_bytes(m.swap_used), Some((colors::SWAP, false)));
                st.big("Swap available", fmt_bytes(m.swap_total - m.swap_used), None);
                // the speed it runs at needs the firmware's list; the modules alone know their standard speed
                let configured = self.slots.as_ref().and_then(|sl| sl.iter().filter_map(|x| x.configured).max());
                let rated = info.modules.iter().filter_map(|x| x.jedec_mts).max();
                match (configured, rated) {
                    (Some(c), _) => st.big("Speed", format!("{c} MT/s"), None),
                    (None, Some(r)) => st.big("Standard speed", format!("{r} MT/s"), None),
                    _ => {}
                }
                if let Some(sl) = &self.slots {
                    st.big("Slots used", format!("{} of {}", sl.iter().filter(|x| x.size.is_some()).count(), sl.len()), None);
                }
                if let Some(t) = hottest(&m.module_temps) {
                    st.big(if m.module_temps.len() > 1 { "Temperature (hottest)" } else { "Temperature" }, format!("{t:.0} °C"), None);
                }
                if !m.zram.is_empty() {
                    let orig: f64 = m.zram.iter().map(|z| z.orig).sum();
                    let used: f64 = m.zram.iter().map(|z| z.mem_used).sum();
                    st.big("Compressed (zram)", fmt_bytes(used), None);
                    st.big("Saved by zram", fmt_bytes((orig - used).max(0.0)), None);
                }
                st.detail("Total", fmt_bytes(m.total));
                if let Some(first) = info.modules.first() {
                    st.detail("Type", format!("{} {}", first.kind, first.form));
                }
                if m.module_temps.is_empty() {
                    st.detail("Temperature", "not reported: needs modules with a sensor and the spd5118 (DDR5) or jc42 (DDR4) kernel module".into());
                }
                st.detail("Buffers", fmt_bytes(m.buffers));
                st.detail("Shared", fmt_bytes(m.shared));
                st.detail("Modified", fmt_bytes(m.dirty));
            }
            Kind::Disk(name) => {
                let Some(di) = info.disks.iter().find(|x| &x.name == name) else { return };
                let x = s.disks.get(&di.name).cloned().unwrap_or_default();
                let health = self.disk_health(s, &di.name);
                // without the drivetemp module the kernel has no SATA temperature; SMART has it
                let smart_temp = health.as_ref().and_then(|h| h.temp).filter(|_| x.temp.is_none());
                st.health = Some(match health {
                    Some(h) => HealthCard::Known(h),
                    None => HealthCard::Unknown {
                        why: if s.health.udisks {
                            "UDisks has no SMART data for this drive (USB drives and virtual disks often have none).".into()
                        } else {
                            "The UDisks2 service isn't running, so SMART can't be read without a password. \
                             Install the udisks2 package, or read it once with smartctl."
                                .into()
                        },
                        disk: di.name.clone(),
                        smartctl: crate::util::which("smartctl").is_some(),
                        busy: self.smart_busy,
                    },
                });
                st.big("Active time", fmt_pct(x.busy), None);
                st.big("Average response time", format!("{:.2} ms", x.resp_ms), None);

                st.big("Read speed", fmt_rate(x.read), Some((d.color, false)));
                st.big("Write speed", fmt_rate(x.write), Some((colors::DISK2, true)));
                st.big("Total read", fmt_bytes(x.total_read), None);
                st.big("Total written", fmt_bytes(x.total_written), None);
                let readable: Vec<_> = x.parts.iter().filter_map(|p| p.space).collect();
                if !readable.is_empty() {
                    let used: f64 = readable.iter().map(|s| s.1).sum();
                    let free: f64 = readable.iter().map(|s| s.2).sum();
                    st.big("Used space", fmt_bytes(used), None);
                    st.big("Free space", fmt_bytes(free), None);
                }
                if let Some(t) = x.temp {
                    let text = match x.temp_max_sensor {
                        Some(m) if m > t + 0.5 => format!("{t:.0} °C"),
                        _ => format!("{t:.0} °C"),
                    };
                    st.big("Temperature", text, None);
                    if let Some(m) = x.temp_max_sensor.filter(|m| *m > t + 0.5) {
                        st.big("Hottest sensor", format!("{m:.0} °C"), None);
                    }
                } else if let Some(t) = smart_temp {
                    st.big("Temperature (SMART)", format!("{t:.0} °C"), None);
                }
                st.detail("Capacity", fmt_bytes(di.size as f64));
                st.detail("Partitions", x.parts.len().to_string());
                if x.temp.is_none() && smart_temp.is_none() {
                    st.detail("Temperature", "not reported: load the drivetemp kernel module, or install udisks2".into());
                }
                st.detail("Type", di.kind.clone());
                st.detail("Device", format!("/dev/{}", di.name));
                st.detail("Removable", if di.removable { "Yes".into() } else { "No".into() });
            }
            Kind::Net(name) => {
                let Some(ni) = info.nics.iter().find(|x| &x.name == name) else { return };
                let x = s.nets.get(&ni.name).cloned().unwrap_or_default();
                st.big("Receive", fmt_bits(x.rx), Some((d.color, false)));
                st.big("Send", fmt_bits(x.tx), Some((d.color, true)));
                st.big("Total received", fmt_bytes(x.total_rx), None);
                st.big("Total sent", fmt_bytes(x.total_tx), None);
                st.detail("Interface name", ni.name.clone());
                st.detail("Connection type", ni.kind.clone());
                st.detail("Link speed", x.speed.map(|v| format!("{v} Mbps")).unwrap_or("–".into()));
                st.detail("State", capitalize(&x.state));
                st.detail("Hardware address", ni.mac.clone());
                st.detail("IPv4 address", x.ipv4.clone());
                st.detail("IPv6 address", x.ipv6.clone());
            }
            Kind::Gpu(i) => {
                let gi = &info.gpus[*i];
                let g = s.gpus.get(&gi.id).cloned().unwrap_or_default();
                st.big("Utilization", fmt_pct(g.util.unwrap_or(0.0)), None);
                st.big(
                    "Memory usage",
                    match (g.mem_used, g.mem_total) {
                        (Some(u), Some(t)) => used_of_total(u, t),
                        _ => "–".into(),
                    },
                    None,
                );
                st.big("Clock speed", fmt_freq(g.clock), None);
                st.big("Memory speed", fmt_freq(g.mem_clock), None);
                st.big("Power draw", g.power.map(|p| format!("{p:.1} W")).unwrap_or("–".into()), None);
                st.big("Temperature", g.temp.map(|t| format!("{t:.0} °C")).unwrap_or("–".into()), None);
                if let Some(t) = g.mem_temp {
                    st.big("Memory temperature", format!("{t:.0} °C"), None);
                }
                if let Some(t) = g.hotspot {
                    st.big("Hotspot", format!("{t:.0} °C"), None);
                }
                if g.mem_temp.is_none() && gi.vendor == "NVIDIA" {
                    st.detail("Memory temperature", "not reported by this card's driver".into());
                }
                st.detail("Max clock", fmt_freq(g.max_clock));
                st.detail("Power limit", g.power_limit.map(|p| format!("{p:.0} W")).unwrap_or("–".into()));
                st.detail("Fan", g.fan.map(|f| format!("{f:.0}%")).unwrap_or("–".into()));
                st.detail("Driver", g.driver_version.clone());
                st.detail("Link", g.link.clone());
                st.detail("PCI slot", gi.slot.clone());
            }
            Kind::Fan { id, chip, .. } => {
                let fan = s.fans.iter().find(|f| &f.id == id);
                let rpm = fan.map(|f| f.rpm).unwrap_or(0.0);
                st.big("Speed", format!("{rpm:.0} RPM"), None);
                if let Some(f) = fan {
                    if let Some(d) = f.duty() {
                        st.big("Power", format!("{d:.0}%"), None);
                        st.detail("Duty cycle", format!("{} of 255", f.pwm.unwrap_or(0)));
                    }
                    if let Some(m) = f.pwm_mode {
                        let who = match m {
                            0 => "Full speed (no control)".to_string(),
                            1 => "Manual (a fixed setting)".to_string(),
                            _ => format!("Automatic, by the board (mode {m})"),
                        };
                        st.detail("Controlled", who);
                    }
                    if f.pwm.is_none() {
                        st.detail("Power", "not reported by this sensor chip".into());
                    }
                }
                st.detail("Sensor chip", chip.clone());
            }
            Kind::Battery => {
                if let Some(b) = &s.battery {
                    st.big("Charge", fmt_pct(b.percent), None);
                    st.big("State", b.status.clone(), None);
                }
            }
        }
    }
}

fn one(data: &History, color: Color32) -> Vec<Series<'_>> {
    vec![Series { data, color, dashed: false }]
}

/// zram devices (what they hold, how well it compresses, the RAM they use),
/// zswap when it's on, and every swap area with its priority.
fn compression_ui(ui: &mut Ui, m: &crate::sys::MemSnap, w: f32, color: Color32) {
    let card = ui.visuals().extreme_bg_color;
    let border = ui.visuals().widgets.noninteractive.bg_stroke;
    let weak = dim(ui);
    let fg = ui.visuals().text_color();
    if !m.zram.is_empty() || m.zswap.is_some() {
        ui.label(RichText::new("Compressed memory").font(FontId::new(16.0, bold())));
        ui.add_space(4.0);
    }
    for z in &m.zram {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 70.0), Sense::hover());
        ui.painter().rect(rect, CornerRadius::same(10), card, border, StrokeKind::Inside);
        let inner = rect.shrink2(Vec2::new(14.0, 9.0));
        let ratio = if z.compr > 0.0 { z.orig / z.compr } else { 0.0 };
        let title = elided(ui, &format!("{}  ·  {}", z.name, z.algorithm), FontId::new(14.5, bold()), fg, inner.width() * 0.45);
        ui.painter().galley(inner.left_top(), title, fg);
        ui.painter().text(
            inner.right_top(),
            egui::Align2::RIGHT_TOP,
            format!("{} stored of {}", fmt_bytes(z.orig), fmt_bytes(z.disksize)),
            FontId::proportional(13.5),
            fg,
        );
        let line = if z.orig > 0.0 {
            format!(
                "Compressed to {} ({ratio:.1}×), using {} of RAM — saves {}",
                fmt_bytes(z.compr),
                fmt_bytes(z.mem_used),
                fmt_bytes((z.orig - z.mem_used).max(0.0))
            )
        } else {
            "Empty".into()
        };
        let g = elided(ui, &line, FontId::proportional(13.0), weak, inner.width());
        ui.painter().galley(inner.left_top() + Vec2::new(0.0, 22.0), g, weak);
        let bar = Rect::from_min_max(egui::pos2(inner.left(), inner.bottom() - 8.0), egui::pos2(inner.right(), inner.bottom()));
        let frac = (z.orig / z.disksize.max(1.0)).clamp(0.0, 1.0) as f32;
        let ram = (z.mem_used / z.disksize.max(1.0)).clamp(0.0, 1.0) as f32;
        ui.painter().rect_filled(bar, CornerRadius::same(4), Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 40));
        ui.painter().rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar.width() * frac, bar.height())), CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 120));
        // the darker part is the RAM it really takes
        ui.painter().rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar.width() * ram, bar.height())), CornerRadius::same(4), color);
        ui.add_space(6.0);
    }
    if let Some((pool, stored)) = m.zswap {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 48.0), Sense::hover());
        ui.painter().rect(rect, CornerRadius::same(10), card, border, StrokeKind::Inside);
        let inner = rect.shrink2(Vec2::new(14.0, 9.0));
        ui.painter().text(inner.left_top(), egui::Align2::LEFT_TOP, "zswap", FontId::new(14.5, bold()), fg);
        ui.painter().text(
            inner.right_top(),
            egui::Align2::RIGHT_TOP,
            format!("holds {} in {} of RAM", fmt_bytes(stored), fmt_bytes(pool)),
            FontId::proportional(13.5),
            fg,
        );
        ui.add_space(6.0);
    }
    if !m.swaps.is_empty() {
        ui.add_space(6.0);
        ui.label(RichText::new("Swap areas (used first: highest priority)").font(FontId::new(16.0, bold())));
        ui.add_space(2.0);
        let mut swaps = m.swaps.clone();
        swaps.sort_by(|a, b| b.priority.cmp(&a.priority));
        egui::Grid::new("swaps").num_columns(4).spacing([24.0, 4.0]).min_row_height(20.0).show(ui, |ui| {
            for a in &swaps {
                ui.label(&a.name);
                ui.label(RichText::new(&a.kind).color(weak));
                ui.label(format!("{} of {}", fmt_bytes(a.used), fmt_bytes(a.size)));
                ui.label(RichText::new(format!("priority {}", a.priority)).color(weak));
                ui.end_row();
            }
        });
    }
}

/// One card per partition: name, label, file system, where it is mounted and a
/// bar of used space with "free of total".
fn partitions_ui(ui: &mut Ui, parts: &[crate::sys::PartSnap], w: f32, color: Color32) {
    ui.label(RichText::new("Partitions").font(FontId::new(16.0, bold())));
    ui.add_space(4.0);
    let card = ui.visuals().extreme_bg_color;
    let border = ui.visuals().widgets.noninteractive.bg_stroke;
    let weak = dim(ui);
    let fg = ui.visuals().text_color();
    for p in parts {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 62.0), Sense::hover());
        ui.painter().rect(rect, CornerRadius::same(10), card, border, StrokeKind::Inside);
        let inner = rect.shrink2(Vec2::new(14.0, 9.0));
        let mut bits = vec![];
        if !p.label.is_empty() {
            bits.push(p.label.clone());
        }
        if !p.fstype.is_empty() {
            bits.push(p.fstype.clone());
        }
        bits.push(fmt_bytes(p.size));
        let t1 = elided(ui, &p.name, FontId::new(14.5, bold()), fg, inner.width() * 0.25);
        let t1w = t1.size().x;
        ui.painter().galley(inner.left_top(), t1, fg);
        let rest = elided(ui, &format!("  {}", bits.join(" · ")), FontId::proportional(13.5), weak, inner.width() * 0.5 - t1w);
        ui.painter().galley(inner.left_top() + Vec2::new(t1w, 1.0), rest, weak);
        let mount_text = if p.mounts.is_empty() {
            "Not mounted".to_string()
        } else {
            let mut m = p.mounts.clone();
            m.sort_by_key(|x| x.len());
            let shown = m.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            if m.len() > 3 { format!("Mounted at {shown} and {} more", m.len() - 3) } else { format!("Mounted at {shown}") }
        };
        let g = elided(ui, &mount_text, FontId::proportional(13.0), weak, inner.width() * 0.6);
        ui.painter().galley(inner.left_top() + Vec2::new(0.0, 22.0), g, weak);
        // right side: free of total, and the bar
        let right = match p.space {
            Some((total, _, free)) => format!("{} free of {}", fmt_bytes(free), fmt_bytes(total)),
            None if p.mounts.is_empty() => String::new(),
            None => "Space can't be read".into(),
        };
        ui.painter().text(inner.right_top(), egui::Align2::RIGHT_TOP, right, FontId::proportional(13.5), fg);
        let bar = Rect::from_min_max(
            egui::pos2(inner.left() + inner.width() * 0.62, inner.bottom() - 12.0),
            egui::pos2(inner.right(), inner.bottom() - 4.0),
        );
        if let Some((total, used, _)) = p.space {
            let frac = (used / total.max(1.0)).clamp(0.0, 1.0) as f32;
            let full = if frac > 0.9 { Color32::from_rgb(229, 165, 10) } else { color };
            ui.painter().rect_filled(bar, CornerRadius::same(4), Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 40));
            let filled = Rect::from_min_size(bar.min, Vec2::new(bar.width() * frac, bar.height()));
            ui.painter().rect_filled(filled, CornerRadius::same(4), full);
            ui.painter().text(
                egui::pos2(bar.left() - 8.0, bar.center().y),
                egui::Align2::RIGHT_CENTER,
                format!("{:.0}% used", frac * 100.0),
                FontId::proportional(12.5),
                weak,
            );
        }
        ui.add_space(6.0);
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub fn elided(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap.max_width = width.max(10.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    ui.fonts_mut(|f| f.layout_job(job))
}

#[derive(Default)]
struct Stats {
    big: Vec<(String, String, Option<(Color32, bool)>)>,
    details: Vec<(String, String)>,
    /// a disk's SMART health, shown as a card above the numbers
    health: Option<HealthCard>,
}

impl Stats {
    fn big(&mut self, title: &str, value: String, accent: Option<(Color32, bool)>) {
        self.big.push((title.into(), value, accent));
    }
    fn detail(&mut self, title: &str, value: String) {
        self.details.push((title.into(), value));
    }
    /// Returns the disk to read with smartctl when its button was pressed.
    fn ui(&self, ui: &mut Ui) -> Option<String> {
        let mut smart = None;
        match &self.health {
            Some(HealthCard::Known(h)) => {
                health_card(ui, h);
                ui.add_space(14.0);
            }
            Some(HealthCard::Unknown { why, disk, smartctl, busy }) => {
                if unknown_health_card(ui, why, *smartctl, *busy) {
                    smart = Some(disk.clone());
                }
                ui.add_space(14.0);
            }
            None => {}
        }
        // two columns of fixed width; a value too long for its column wraps instead of
        // running past the window edge
        let gap = 20.0;
        let col_w = ((ui.available_width() - gap) / 2.0).floor();
        for pair in self.big.chunks(2) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (title, value, accent) in pair {
                    ui.allocate_ui_with_layout(Vec2::new(col_w, 0.0), Layout::left_to_right(Align::Min), |ui| {
                        ui.set_width(col_w);
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if let Some((color, dashed)) = accent {
                            let (r, _) = ui.allocate_exact_size(Vec2::new(3.0, 46.0), Sense::hover());
                            if *dashed {
                                let mut y = r.top();
                                while y < r.bottom() {
                                    ui.painter().rect_filled(Rect::from_min_size(Pos2::new(r.left(), y), Vec2::new(3.0, 3.0)), 0.0, *color);
                                    y += 6.0;
                                }
                            } else {
                                ui.painter().rect_filled(r, CornerRadius::same(1), *color);
                            }
                        }
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(egui::Label::new(RichText::new(title).size(13.5)).wrap());
                            ui.add(egui::Label::new(RichText::new(value).font(FontId::new(20.0, bold()))).wrap());
                        });
                    });
                }
            });
            ui.add_space(14.0);
        }
        ui.add_space(18.0);
        kv_rows(ui, self.details.iter().map(|(k, v)| (format!("{k}:"), v.clone())), 0.42);
        let _ = (Stroke::NONE, StrokeKind::Inside);
        smart
    }
}

/// A disk's SMART health: a coloured status line, what is wrong, and the key values.
fn health_card(ui: &mut Ui, h: &crate::health::DiskHealth) {
    use crate::health::Level;
    let color = match h.level {
        Level::Good => Color32::from_rgb(46, 194, 126),
        Level::Warning => Color32::from_rgb(229, 165, 10),
        Level::Failing => Color32::from_rgb(224, 27, 36),
    };
    egui::Frame::new()
        .fill(color.gamma_multiply(0.14))
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.6)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 6.0, color);
                ui.label(RichText::new(format!("Drive health: {}", h.label())).font(FontId::new(17.0, bold())));
            });
            for (_, p) in &h.problems {
                ui.label(format!("• {}", capitalize(p)));
            }
            if !h.facts.is_empty() {
                ui.add_space(4.0);
                kv_rows(ui, h.facts.iter().cloned(), 0.48);
            }
            let from = if h.source == "UDisks" { "From SMART, read by UDisks" } else { "From SMART, read with smartctl when you asked" };
            ui.label(RichText::new(from).size(12.0).color(dim(ui)));
        });
}

/// The health card when there's no SMART data: why, and a button to read it with smartctl.
/// Returns whether the button was pressed.
fn unknown_health_card(ui: &mut Ui, why: &str, smartctl: bool, busy: bool) -> bool {
    let mut pressed = false;
    let color = dim(ui);
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                ui.painter().circle_stroke(r.center(), 5.5, egui::Stroke::new(1.5, color));
                ui.label(RichText::new("Drive health: unknown").font(FontId::new(17.0, bold())));
            });
            ui.add(egui::Label::new(RichText::new(why).color(color)).wrap());
            ui.add_space(4.0);
            if smartctl {
                ui.horizontal(|ui| {
                    if ui.add_enabled(!busy, egui::Button::new("Read with smartctl")).on_hover_text("Runs smartctl as administrator; asks for your password").clicked() {
                        pressed = true;
                    }
                    if busy {
                        ui.spinner();
                    }
                });
            } else {
                ui.label(RichText::new("Or install smartmontools to read it with smartctl.").size(12.5).color(color));
            }
        });
    pressed
}

/// Label/value rows that fit the width they're given: the label column takes
/// `label_share` of it and both columns wrap instead of running off the edge.
fn kv_rows(ui: &mut Ui, rows: impl Iterator<Item = (String, String)>, label_share: f32) {
    let width = ui.available_width();
    let label_w = (width * label_share).floor();
    let gap = 12.0;
    let color = dim(ui);
    ui.spacing_mut().item_spacing.y = 4.0;
    for (k, v) in rows {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(Vec2::new(label_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(label_w);
                ui.add(egui::Label::new(RichText::new(k).color(color)).wrap());
            });
            ui.allocate_ui_with_layout(Vec2::new((width - label_w - gap).max(40.0), 0.0), Layout::top_down(Align::Min), |ui| {
                ui.add(egui::Label::new(v).wrap());
            });
        });
    }
}

/// the highest of (name, °C) readings
fn hottest(temps: &[(String, f64)]) -> Option<f64> {
    temps.iter().map(|t| t.1).reduce(f64::max)
}

/// "1.45 / 24.0 GiB" (one unit when both share it), else "512 MiB / 24.0 GiB"
fn used_of_total(used: f64, total: f64) -> String {
    let (u, t) = (fmt_bytes(used), fmt_bytes(total));
    match (u.rsplit_once(' '), t.rsplit_once(' ')) {
        (Some((un, uu)), Some((_, tu))) if uu == tu => format!("{un} / {t}"),
        _ => format!("{u} / {t}"),
    }
}

/// Module sizes as they're sold: "32 GB" (whole GiB), else the usual byte format.
fn module_size(bytes: u64) -> String {
    if bytes > 0 && bytes % (1 << 30) == 0 { format!("{} GB", bytes >> 30) } else { fmt_bytes(bytes as f64) }
}
