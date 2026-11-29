//! The Services tab: systemd services with usage and start/stop/restart.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{self, Align, Color32, FontId, Layout, RichText, Sense, Ui, Vec2};
use egui_extras::{Column, TableBuilder};

use crate::actions::{self, Msg};
use crate::icons::{self, Icon};
use crate::sys::{Snapshot, Unit};
use crate::util::fmt_bytes;
use crate::{Ctx, dim, heavy};

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Filter {
    All,
    Running,
    Failed,
    Stopped,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum SortCol {
    Name,
    Pid,
    Cpu,
    Mem,
    Desc,
}

#[derive(Clone, Debug, Default)]
struct Row {
    unit: Unit,
    pid: i32,
    cpu: f64,
    mem: f64,
}

struct Details {
    unit: String,
    user: bool,
    description: String,
    state: String,
    props: Vec<(String, String)>,
    log: Option<String>,
}

pub struct Services {
    user: bool,
    filter: Filter,
    sort: SortCol,
    descending: bool,
    rows_system: Vec<Row>,
    rows_user: Vec<Row>,
    selected: Option<String>,
    details: Option<Details>,
    /// row order shown last frame; kept while the pointer is over the list
    order: HashMap<String, usize>,
    freeze: bool,
}

/// What the Services tab remembers between runs.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ServicesState {
    user: Option<bool>,
    filter: Option<Filter>,
    sort: Option<SortCol>,
    descending: Option<bool>,
}

impl Services {
    pub fn state(&self) -> ServicesState {
        ServicesState { user: Some(self.user), filter: Some(self.filter), sort: Some(self.sort), descending: Some(self.descending) }
    }
    pub fn restore(&mut self, s: ServicesState) {
        self.user = s.user.unwrap_or(self.user);
        self.filter = s.filter.unwrap_or(self.filter);
        self.sort = s.sort.unwrap_or(self.sort);
        self.descending = s.descending.unwrap_or(self.descending);
    }
}

impl Default for Services {
    fn default() -> Self {
        Services {
            user: false,
            filter: Filter::All,
            sort: SortCol::Name,
            descending: false,
            rows_system: vec![],
            rows_user: vec![],
            selected: None,
            details: None,
            order: HashMap::new(),
            freeze: false,
        }
    }
}

impl Services {
    pub fn ingest(&mut self, s: &Snapshot) {
        let mut usage: HashMap<(bool, &str), (f64, f64, i32)> = HashMap::new();
        for p in &s.procs {
            if let Some(svc) = &p.service {
                let e = usage.entry((p.user_scope, svc)).or_insert((0.0, 0.0, 0));
                e.0 += p.cpu;
                e.1 += p.mem;
                if e.2 == 0 || p.pid < e.2 {
                    e.2 = p.pid;
                }
            }
        }
        let mk = |units: &Arc<Vec<Unit>>, user: bool| -> Vec<Row> {
            units
                .iter()
                .map(|u| {
                    let (cpu, mem, pid) = usage.get(&(user, u.unit.as_str())).copied().unwrap_or((0.0, 0.0, 0));
                    Row { unit: u.clone(), pid, cpu, mem }
                })
                .collect()
        };
        self.rows_system = mk(&s.services_system, false);
        self.rows_user = mk(&s.services_user, true);
    }

    pub fn on_msg(&mut self, m: Msg) {
        if let Msg::ServiceDetails { unit, props, log } = m {
            if let Some(d) = &mut self.details {
                if d.unit == unit {
                    d.props = props;
                    d.log = Some(log);
                }
            }
        }
    }

    fn rows(&self) -> &Vec<Row> {
        if self.user { &self.rows_user } else { &self.rows_system }
    }

    pub fn ui(&mut self, ui: &mut Ui, _s: &Arc<Snapshot>, search: &str, ctx: &Ctx) {
        let q = search.trim().to_lowercase();
        let selected = self.selected.as_ref().and_then(|k| self.rows().iter().find(|r| &r.unit.unit == k)).cloned();
        let running = selected.as_ref().map(|r| matches!(r.unit.active.as_str(), "active" | "activating" | "reloading")).unwrap_or(false);
        let has = selected.is_some();
        let all = self.rows();
        let n_running = all.iter().filter(|r| r.unit.sub == "running").count();
        let n_failed = all.iter().filter(|r| r.unit.active == "failed").count();
        let n_total = all.len();

        egui::Frame::new().inner_margin(egui::Margin { left: 20, right: 20, top: 12, bottom: 8 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(RichText::new(format!("{n_running} Running Services")).font(FontId::new(22.0, heavy())));
                    ui.label(RichText::new(format!("{n_failed} failed services out of a total of {n_total}")).color(dim(ui)));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icons::button(ui, Icon::Info, "Details", has).clicked() {
                        self.open_details(ctx);
                    }
                    let unit = selected.as_ref().map(|r| r.unit.unit.clone()).unwrap_or_default();
                    for (icon, label, method, enabled) in [
                        (Icon::Restart, "Restart", "RestartUnit", has && running),
                        (Icon::Square, "Stop", "StopUnit", has && running),
                        (Icon::Play, "Start", "StartUnit", has && !running),
                    ] {
                        if icons::button(ui, icon, label, enabled).clicked() {
                            actions::control_service(unit.clone(), self.user, method, &ctx.pending, ctx.tx.clone(), ctx.waker());
                            ctx.poke();
                        }
                    }
                    ui.add_space(12.0);
                    egui::ComboBox::from_id_salt("svc-filter")
                        .selected_text(match self.filter {
                            Filter::All => "All",
                            Filter::Running => "Running",
                            Filter::Failed => "Failed",
                            Filter::Stopped => "Stopped",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.filter, Filter::All, "All");
                            ui.selectable_value(&mut self.filter, Filter::Running, "Running");
                            ui.selectable_value(&mut self.filter, Filter::Failed, "Failed");
                            ui.selectable_value(&mut self.filter, Filter::Stopped, "Stopped");
                        });
                    if ui.selectable_label(self.user, "User").clicked() {
                        self.user = true;
                        self.selected = None;
                    }
                    if ui.selectable_label(!self.user, "System").clicked() {
                        self.user = false;
                        self.selected = None;
                    }
                });
            });
        });

        let mut rows: Vec<Row> = self
            .rows()
            .iter()
            .filter(|r| match self.filter {
                Filter::All => true,
                Filter::Running => r.unit.sub == "running",
                Filter::Failed => r.unit.active == "failed",
                Filter::Stopped => matches!(r.unit.active.as_str(), "inactive" | "failed"),
            })
            .filter(|r| q.is_empty() || r.unit.unit.to_lowercase().contains(&q) || r.unit.description.to_lowercase().contains(&q))
            .cloned()
            .collect();
        let frozen = self.freeze && !self.order.is_empty();
        rows.sort_by(|a, b| {
            if frozen {
                match (self.order.get(&a.unit.unit), self.order.get(&b.unit.unit)) {
                    (Some(x), Some(y)) => return x.cmp(y),
                    (Some(_), None) => return std::cmp::Ordering::Less,
                    (None, Some(_)) => return std::cmp::Ordering::Greater,
                    _ => {}
                }
            }
            let f = |x: f64, y: f64| x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal);
            let o = match self.sort {
                SortCol::Name => a.unit.unit.to_lowercase().cmp(&b.unit.unit.to_lowercase()),
                SortCol::Pid => a.pid.cmp(&b.pid),
                SortCol::Cpu => f(a.cpu, b.cpu),
                SortCol::Mem => f(a.mem, b.mem),
                SortCol::Desc => a.unit.description.to_lowercase().cmp(&b.unit.description.to_lowercase()),
            };
            if self.descending { o.reverse() } else { o }
        });
        self.order = rows.iter().enumerate().map(|(i, r)| (r.unit.unit.clone(), i)).collect();

        let fill = ui.visuals().extreme_bg_color;
        let border = ui.visuals().widgets.noninteractive.bg_stroke;
        let mut select = None;
        let mut open = false;
        // arrow keys move the selection, Enter opens the details
        let mut scroll_to = None;
        if !ui.ctx().egui_wants_keyboard_input() && !rows.is_empty() {
            let (up, down, enter) = ui.ctx().input_mut(|i| {
                (
                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                )
            });
            let cur = self.selected.as_ref().and_then(|k| rows.iter().position(|r| &r.unit.unit == k));
            let next = match (cur, up, down) {
                (None, _, true) | (None, true, _) => Some(0),
                (Some(i), true, _) => Some(i.saturating_sub(1)),
                (Some(i), _, true) => Some((i + 1).min(rows.len() - 1)),
                _ => None,
            };
            if let Some(n) = next {
                select = Some(rows[n].unit.unit.clone());
                scroll_to = Some(n);
            }
            if enter && cur.is_some() {
                open = true;
            }
        }
        let frame = egui::Frame::new()
            .fill(fill)
            .stroke(border)
            .corner_radius(12)
            .outer_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 12 })
            .inner_margin(egui::Margin::symmetric(4, 4))
            .show(ui, |ui| {
                let mut table = TableBuilder::new(ui);
                if let Some(n) = scroll_to {
                    table = table.scroll_to_row(n, None);
                }
                table
                    .id_salt("svc-table")
                    .resizable(true)
                    .sense(Sense::click())
                    .auto_shrink([false, false])
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::initial(320.0).at_least(160.0).clip(true))
                    .column(Column::initial(80.0))
                    .column(Column::initial(80.0))
                    .column(Column::initial(105.0))
                    .column(Column::remainder().clip(true))
                    .header(32.0, |mut h| {
                        for (col, title, right) in [
                            (SortCol::Name, "Name", false),
                            (SortCol::Pid, "PID", true),
                            (SortCol::Cpu, "CPU", true),
                            (SortCol::Mem, "Memory", true),
                            (SortCol::Desc, "Description", false),
                        ] {
                            h.col(|ui| {
                                let arrow = if self.sort == col { if self.descending { " ▼" } else { " ▲" } } else { "" };
                                let layout = if right { Layout::right_to_left(Align::Center) } else { Layout::left_to_right(Align::Center) };
                                ui.with_layout(layout, |ui| {
                                    let r = ui.add(egui::Label::new(RichText::new(format!("{title}{arrow}")).size(12.5).color(dim(ui))).sense(Sense::click()));
                                    if r.clicked() {
                                        self.order.clear();
                                        if self.sort == col {
                                            self.descending = !self.descending;
                                        } else {
                                            self.sort = col;
                                            self.descending = matches!(col, SortCol::Cpu | SortCol::Mem);
                                        }
                                    }
                                });
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(30.0, rows.len(), |mut row| {
                            let r = &rows[row.index()];
                            row.set_selected(self.selected.as_deref() == Some(r.unit.unit.as_str()));
                            row.col(|ui| {
                                let (icon, color) = match (r.unit.active.as_str(), r.unit.sub.as_str()) {
                                    (_, "running") => (Icon::Play, Color32::from_rgb(46, 194, 126)),
                                    ("failed", _) => (Icon::Close, Color32::from_rgb(224, 27, 36)),
                                    ("activating", _) | ("deactivating", _) => (Icon::Restart, Color32::from_rgb(229, 165, 10)),
                                    (_, "exited") => (Icon::Check, dim(ui)),
                                    _ => (Icon::Square, dim(ui)),
                                };
                                let (rect, resp) = ui.allocate_exact_size(Vec2::new(16.0, 18.0), Sense::hover());
                                icons::paint(ui, egui::Rect::from_center_size(rect.center(), Vec2::splat(11.0)), icon, color);
                                resp.on_hover_text(format!("{} ({})", r.unit.active, r.unit.sub));
                                ui.add(egui::Label::new(r.unit.unit.trim_end_matches(".service")).truncate());
                            });
                            let has_proc = r.pid != 0;
                            for (text, right) in [
                                (if has_proc { r.pid.to_string() } else { String::new() }, true),
                                (if has_proc { format!("{:.1}%", r.cpu) } else { String::new() }, true),
                                (if has_proc { fmt_bytes(r.mem) } else { String::new() }, true),
                                (r.unit.description.clone(), false),
                            ] {
                                row.col(|ui| {
                                    if right {
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(text));
                                    } else {
                                        ui.add(egui::Label::new(text).truncate());
                                    }
                                });
                            }
                            let resp = row.response();
                            if resp.hovered() {
                                // list rows keep the normal arrow, like a file manager's
                                resp.ctx.set_cursor_icon(egui::CursorIcon::Default);
                            }
                            if resp.clicked() {
                                select = Some(r.unit.unit.clone());
                            }
                            if resp.double_clicked() {
                                select = Some(r.unit.unit.clone());
                                open = true;
                            }
                        });
                    });
            });
        let mut body = frame.response.rect;
        body.min.y += 36.0;
        self.freeze = ui.rect_contains_pointer(body);
        if let Some(k) = select {
            self.selected = Some(k);
        }
        if open {
            self.open_details(ctx);
        }
    }

    fn open_details(&mut self, ctx: &Ctx) {
        let Some(k) = self.selected.clone() else { return };
        let Some(r) = self.rows().iter().find(|r| r.unit.unit == k).cloned() else { return };
        self.details = Some(Details {
            unit: k.clone(),
            user: self.user,
            description: r.unit.description.clone(),
            state: format!("{} ({})", r.unit.active, r.unit.sub),
            props: vec![],
            log: None,
        });
        actions::load_service_details(k, self.user, ctx.tx.clone(), ctx.waker());
    }

    pub fn dialogs(&mut self, ectx: &egui::Context, _ctx: &Ctx) {
        let Some(d) = &self.details else { return };
        let r = egui::Modal::new(egui::Id::unique("svc-details")).show(ectx, |ui| {
            ui.set_width(700.0);
            ui.label(RichText::new(&d.unit).font(FontId::new(20.0, heavy())));
            ui.add_space(8.0);
            let prop = |k: &str| d.props.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
            let loading = d.log.is_none();
            let pending = || if loading { "…".to_string() } else { "–".to_string() };
            let rows = [
                ("Description", d.description.clone()),
                ("State", d.state.clone()),
                ("Main process", prop("MainPID").filter(|p| p != "0").unwrap_or_else(pending)),
                ("Enabled at start-up", prop("UnitFileState").unwrap_or_else(pending)),
                ("User", prop("User").unwrap_or_else(|| if loading { "…".into() } else if d.user { "you".into() } else { "root".into() })),
                ("Unit file", prop("FragmentPath").unwrap_or_else(pending)),
                ("Started", prop("ActiveEnterTimestamp").unwrap_or_else(pending)),
            ];
            egui::Grid::new("svc-props").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                for (k, v) in rows {
                    ui.label(RichText::new(k).color(dim(ui)));
                    ui.add(egui::Label::new(v).wrap());
                    ui.end_row();
                }
            });
            ui.add_space(12.0);
            ui.label(RichText::new("Recent log").strong());
            let fill = ui.visuals().extreme_bg_color;
            egui::Frame::new().fill(fill).corner_radius(10).inner_margin(10).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).stick_to_bottom(true).show(ui, |ui| {
                    let text = d.log.clone().unwrap_or_else(|| "Loading…".into());
                    ui.add(egui::Label::new(RichText::new(text).monospace().size(12.0)).wrap().selectable(true));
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
