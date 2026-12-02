//! Task Center: a task manager for the Linux desktop.

mod actions;
mod apps;
mod desktop;
mod dimm;
mod graph;
mod health;
mod icons;
mod perf;
mod services;
mod sys;
mod update;
mod util;

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Key, Layout,
    Margin, RichText, Stroke, TextStyle, Theme, Vec2,
};

use actions::{APP_ID, APP_NAME, Msg};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Performance,
    Apps,
    Services,
}

pub const ACCENT: Color32 = Color32::from_rgb(53, 132, 228);

pub fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn heavy() -> FontFamily {
    FontFamily::Name("heavy".into())
}

pub fn dim(ui: &egui::Ui) -> Color32 {
    ui.visuals().weak_text_color()
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Settings {
    speed_ms: Option<u64>,
    tab: Option<String>,
    /// look for a new release on GitHub at start (default: yes)
    check_updates: Option<bool>,
    perf: Option<perf::PerfState>,
    apps: Option<apps::AppsState>,
    services: Option<services::ServicesState>,
    /// window size in points, and whether it was maximized
    window: Option<[f32; 2]>,
    maximized: Option<bool>,
}

fn settings_path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    std::env::var("XDG_CONFIG_HOME").unwrap_or(format!("{home}/.config")) + "/task-center/settings.json"
}

fn load_settings() -> Settings {
    std::fs::read_to_string(settings_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub struct Ctx {
    pub tx: Sender<Msg>,
    /// actions still running (stopping a container can take seconds)
    pub pending: actions::Pending,
    pub egui: egui::Context,
    pub shared: Arc<sys::Shared>,
}

impl Ctx {
    pub fn toast(&self, text: impl Into<String>) {
        let _ = self.tx.send(Msg::Toast(text.into()));
        self.egui.request_repaint();
    }
    pub fn poke(&self) {
        self.shared.wake();
    }
    pub fn waker(&self) -> impl Fn() + Send + 'static {
        let c = self.egui.clone();
        move || c.request_repaint()
    }
}

/// the outcome of a "Check for updates": the latest release, or why it failed
type UpdateCheck = Result<update::Release, String>;

struct TaskCenter {
    info: Arc<sys::StaticInfo>,
    shared: Arc<sys::Shared>,
    snap: Option<Arc<sys::Snapshot>>,
    last_seq: u64,
    arrived: Option<Instant>,
    sample_gap: f64,
    tab: Tab,
    perf: perf::Perf,
    apps: apps::Apps,
    services: services::Services,
    toasts: Vec<(String, Instant)>,
    rx: Receiver<Msg>,
    ctx: Ctx,
    search: String,
    search_open: bool,
    paused: bool,
    speed_ms: u64,
    show_shortcuts: bool,
    show_about: bool,
    /// the "Check for updates" dialog: None while closed, Some(None) while checking
    update_check: Option<Option<UpdateCheck>>,
    started: Instant,
    shot_requested: bool,
    /// a command waiting for the sudo password, and the password typed so far
    elevate: Option<(actions::Elevate, String)>,
    check_updates: bool,
    last_update_check: Option<Instant>,
    /// a newer release, until the user dismisses it
    update: Option<update::Release>,
    updating: bool,
    /// the version that was installed and runs after a restart
    updated: Option<String>,
    /// window size and maximized state, as last seen
    window: Option<[f32; 2]>,
    maximized: bool,
    /// the settings as last written, to write only when something changed
    saved_json: String,
    saved_at: Instant,
    /// reader crashes already reported
    seen_restarts: u64,
}

impl TaskCenter {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        setup_fonts(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);
        let settings = load_settings();
        let speed_ms = settings.speed_ms.unwrap_or(1000);
        let info = Arc::new(sys::load_static());
        let ectx = cc.egui_ctx.clone();
        let shared = sys::start(info.clone(), move || ectx.request_repaint(), speed_ms);
        let (tx, rx) = channel();
        let tab = match std::env::var("TASK_CENTER_PAGE").ok().or(settings.tab).as_deref() {
            Some("apps") => Tab::Apps,
            Some("services") => Tab::Services,
            _ => Tab::Performance,
        };
        let mut perf = perf::Perf::new(&info);
        let mut apps = apps::Apps::new(info.gpus.iter().map(|g| (g.id.clone(), g.name.clone())).collect());
        let mut services = services::Services::default();
        if let Some(p) = settings.perf {
            perf.restore(p);
        }
        if let Some(a) = settings.apps {
            apps.restore(a);
        }
        if let Some(sv) = settings.services {
            services.restore(sv);
        }
        TaskCenter {
            perf,
            apps,
            services,
            info,
            ctx: Ctx { tx, pending: actions::Pending::default(), egui: cc.egui_ctx.clone(), shared: shared.clone() },
            shared,
            snap: None,
            last_seq: 0,
            arrived: None,
            sample_gap: speed_ms as f64 / 1000.0,
            tab,
            toasts: vec![],
            rx,
            search: String::new(),
            search_open: false,
            paused: false,
            speed_ms,
            show_shortcuts: false,
            show_about: false,
            update_check: None,
            started: Instant::now(),
            shot_requested: false,
            elevate: None,
            check_updates: settings.check_updates.unwrap_or(true) && std::env::var_os("TASK_CENTER_SHOT").is_none(),
            last_update_check: None,
            update: None,
            updating: false,
            updated: None,
            window: settings.window,
            maximized: settings.maximized.unwrap_or(false),
            saved_json: String::new(),
            saved_at: Instant::now(),
            seen_restarts: 0,
        }
    }

    fn settings(&self) -> Settings {
        Settings {
            speed_ms: Some(self.speed_ms),
            tab: Some(
                match self.tab {
                    Tab::Performance => "performance",
                    Tab::Apps => "apps",
                    Tab::Services => "services",
                }
                .into(),
            ),
            check_updates: Some(self.check_updates),
            perf: Some(self.perf.state()),
            apps: Some(self.apps.state()),
            services: Some(self.services.state()),
            window: self.window,
            maximized: Some(self.maximized),
        }
    }

    /// Writes the settings file if anything changed since the last write.
    fn save_settings(&mut self) {
        if std::env::var_os("TASK_CENTER_SHOT").is_some() {
            return; // a screenshot run must not change the user's settings
        }
        let json = serde_json::to_string_pretty(&self.settings()).unwrap_or_default();
        if json == self.saved_json {
            return;
        }
        let path = settings_path();
        if let Some(dir) = std::path::Path::new(&path).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // write and rename, so a crash mid-write can't leave a broken file
        let tmp = format!("{path}.tmp");
        if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            self.saved_json = json;
        }
    }

    fn pull(&mut self) {
        let latest = sys::lock(&self.shared.latest).clone();
        if let Some(s) = latest {
            if s.seq != self.last_seq && !self.paused {
                self.last_seq = s.seq;
                let now = Instant::now();
                if let Some(prev) = self.arrived {
                    // measured time between samples, eased so one late sample doesn't jerk the speed
                    let gap = now.duration_since(prev).as_secs_f64().clamp(0.1, 10.0);
                    self.sample_gap = self.sample_gap * 0.7 + gap * 0.3;
                }
                self.arrived = Some(now);
                if !Arc::ptr_eq(&s.info, &self.info) {
                    // a disk or network card was plugged in or removed
                    let old = self.info.clone();
                    for d in s.info.disks.iter().filter(|d| !old.disks.iter().any(|o| o.name == d.name)) {
                        self.toasts.push((format!("Disk connected: {} ({})", d.model, d.name), now));
                    }
                    for d in old.disks.iter().filter(|d| !s.info.disks.iter().any(|o| o.name == d.name)) {
                        self.toasts.push((format!("Disk removed: {} ({})", d.model, d.name), now));
                    }
                    for n in s.info.nics.iter().filter(|n| !old.nics.iter().any(|o| o.name == n.name)) {
                        self.toasts.push((format!("Network card connected: {}", n.name), now));
                    }
                    for n in old.nics.iter().filter(|n| !s.info.nics.iter().any(|o| o.name == n.name)) {
                        self.toasts.push((format!("Network card removed: {}", n.name), now));
                    }
                    self.info = s.info.clone();
                    self.perf.sync(&self.info);
                }
                self.perf.ingest(&s);
                self.apps.ingest(&s);
                self.services.ingest(&s);
                self.snap = Some(s);
            }
        }
        let restarts = self.shared.restarts.load(Ordering::Relaxed);
        if restarts != self.seen_restarts {
            // said once: a reader that keeps crashing shows up in the "numbers are old" bar
            if self.seen_restarts == 0 {
                self.toasts.push(("A data reader crashed and was started again".into(), Instant::now()));
            }
            self.seen_restarts = restarts;
        }
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Toast(t) => self.toasts.push((t, Instant::now())),
                Msg::NeedPassword(e) => self.elevate = Some((e, String::new())),
                Msg::MemorySlots(slots) => {
                    let used = slots.iter().filter(|s| s.size.is_some()).count();
                    self.toasts.push((format!("Read {} memory slots ({used} in use)", slots.len()), Instant::now()));
                    dimm::save_slots(&self.info.modules, &slots);
                    self.perf.slots = Some(slots);
                }
                Msg::Health(disk, h) => {
                    self.toasts.push((format!("Read the health of {disk}: {}", h.summary()), Instant::now()));
                    self.perf.smart.insert(disk, h);
                }
                Msg::UpdateChecked(result) => {
                    if let Ok(r) = &result
                        && update::is_newer(&r.version, env!("CARGO_PKG_VERSION"))
                        && self.updated.is_none()
                    {
                        self.update = Some(r.clone());
                    }
                    if self.update_check.is_some() {
                        self.update_check = Some(Some(result));
                    }
                }
                Msg::UpdateAvailable(r) => {
                    if self.updated.is_none() && !self.updating {
                        self.update = Some(r);
                    }
                }
                Msg::UpdateInstalled(v) => {
                    self.updating = false;
                    self.update = None;
                    self.updated = Some(v);
                }
                Msg::UpdateFailed(e) => {
                    self.updating = false;
                    self.toasts.push((format!("Update failed: {e}"), Instant::now()));
                }
                other => self.services.on_msg(other),
            }
        }
        self.toasts.retain(|(_, t)| t.elapsed() < Duration::from_secs(4));
        if !self.paused {
            if let Some(a) = self.arrived {
                self.perf.phase = (a.elapsed().as_secs_f64() / self.sample_gap.max(0.1)).min(1.0);
            }
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let full = ui.available_rect_before_wrap();
        ui.horizontal_centered(|ui| {
            ui.add_space(6.0);
            if self.tab == Tab::Performance {
                let r = icons::toggle(ui, icons::Icon::Sidebar, self.perf.sidebar).on_hover_text("Show device list");
                if r.clicked() {
                    self.perf.sidebar = !self.perf.sidebar;
                }
            } else {
                let r = icons::toggle(ui, icons::Icon::Search, self.search_open).on_hover_text("Search (Ctrl+F)");
                if r.clicked() {
                    self.search_open = !self.search_open;
                    if !self.search_open {
                        self.search.clear();
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                let menu = ui.menu_button(RichText::new("    ").size(17.0), |ui| {
                    ui.set_min_width(220.0);
                    ui.label(RichText::new("Update speed").color(dim(ui)));
                    for (ms, label) in [(500, "Very fast (½ second)"), (1000, "Fast (1 second)"), (2000, "Normal (2 seconds)"), (4000, "Slow (4 seconds)")] {
                        if ui.radio(self.speed_ms == ms, label).clicked() {
                            self.speed_ms = ms;
                            self.shared.interval_ms.store(ms, Ordering::Relaxed);
                            self.ctx.poke();
                            self.save_settings();
                        }
                    }
                    ui.separator();
                    if ui.checkbox(&mut self.paused, "Pause updates").changed() {
                        self.ctx.toast(if self.paused { "Updates paused" } else { "Updates resumed" });
                    }
                    ui.separator();
                    if ui.button("Check for updates").clicked() {
                        self.last_update_check = Some(Instant::now());
                        self.update_check = Some(None);
                        update::check(false, self.ctx.tx.clone(), self.ctx.waker());
                        ui.close();
                    }
                    if ui.checkbox(&mut self.check_updates, "Check for updates automatically").changed() {
                        self.save_settings();
                    }
                    ui.separator();
                    if ui.button("Keyboard shortcuts").clicked() {
                        self.show_shortcuts = true;
                        ui.close();
                    }
                    if ui.button(format!("About {APP_NAME}")).clicked() {
                        self.show_about = true;
                        ui.close();
                    }
                });
                let color = ui.visuals().text_color();
                icons::paint(ui, egui::Rect::from_center_size(menu.response.rect.center(), Vec2::splat(16.0)), icons::Icon::Menu, color);
            });
        });
        // the tab switcher, centred over the whole header
        let tabs = [(Tab::Performance, "Performance"), (Tab::Apps, "Apps"), (Tab::Services, "Services")];
        let narrow = full.width() < 560.0;
        let w = if narrow { 90.0 } else { 140.0 };
        let total = w * 3.0 + 8.0;
        let rect = egui::Rect::from_center_size(full.center(), Vec2::new(total, 34.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (t, label) in tabs {
                let active = self.tab == t;
                let (r, resp) = ui.allocate_exact_size(Vec2::new(w - 4.0, 34.0), egui::Sense::click());
                let v = ui.visuals();
                let fill = if active {
                    if v.dark_mode { Color32::from_rgba_unmultiplied(255, 255, 255, 36) } else { Color32::from_rgba_unmultiplied(0, 0, 6, 26) }
                } else if resp.hovered() {
                    if v.dark_mode { Color32::from_rgba_unmultiplied(255, 255, 255, 14) } else { Color32::from_rgba_unmultiplied(0, 0, 6, 10) }
                } else {
                    Color32::TRANSPARENT
                };
                ui.painter().rect_filled(r, CornerRadius::same(9), fill);
                let color = if active || resp.hovered() { v.text_color() } else { v.weak_text_color() };
                ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::new(15.0, bold()), color);
                if active {
                    // a short accent line under the active tab
                    let line = egui::Rect::from_center_size(egui::pos2(r.center().x, r.bottom() - 2.5), Vec2::new(28.0, 3.0));
                    ui.painter().rect_filled(line, CornerRadius::same(2), ACCENT);
                }
                if resp.clicked() {
                    self.switch(t);
                }
            }
        });
    }

    fn switch(&mut self, t: Tab) {
        if self.tab != t {
            self.tab = t;
            self.search.clear();
            self.search_open = false;
            self.ctx.poke();
            self.save_settings();
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let (find, one, two, three) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::COMMAND, Key::F),
                i.consume_key(egui::Modifiers::COMMAND, Key::Num1),
                i.consume_key(egui::Modifiers::COMMAND, Key::Num2),
                i.consume_key(egui::Modifiers::COMMAND, Key::Num3),
            )
        });
        if find {
            if self.tab == Tab::Performance {
                self.switch(Tab::Apps);
            }
            self.search_open = true;
        }
        if one {
            self.switch(Tab::Performance);
        }
        if two {
            self.switch(Tab::Apps);
        }
        if three {
            self.switch(Tab::Services);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Q)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.search_open && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            self.search_open = false;
            self.search.clear();
        }
    }

    /// The sudo password prompt for an action that needs root.
    fn password_dialog(&mut self, ctx: &egui::Context) {
        let Some((e, password)) = &mut self.elevate else { return };
        let mut submit = false;
        let mut cancel = false;
        let r = egui::Modal::new(egui::Id::unique("sudo-password")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(RichText::new("Administrator password").font(FontId::new(18.0, heavy())));
            ui.add_space(4.0);
            ui.label(format!("To {}, Task Center needs to run this as root with sudo:", e.what));
            ui.label(RichText::new(e.argv.join(" ")).monospace().color(dim(ui)));
            ui.add_space(8.0);
            let edit = ui.add(
                egui::TextEdit::singleline(password).password(true).hint_text("Your password").desired_width(f32::INFINITY),
            );
            if !edit.has_focus() && password.is_empty() {
                edit.request_focus();
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                submit = true;
            }
            if let Some(err) = &e.error {
                ui.label(RichText::new(err).color(Color32::from_rgb(224, 27, 36)));
            }
            ui.add_space(10.0);
            ui.columns(2, |c| {
                if c[0].add_sized(Vec2::new(c[0].available_width(), 34.0), egui::Button::new("Cancel")).clicked() {
                    cancel = true;
                }
                if c[1].add_sized(Vec2::new(c[1].available_width(), 34.0), egui::Button::new("Authenticate")).clicked() {
                    submit = true;
                }
            });
        });
        if submit && !password.is_empty() {
            let (e, password) = self.elevate.take().unwrap();
            actions::run_elevated(e, password, &self.ctx.pending, self.ctx.tx.clone(), self.ctx.waker());
            self.ctx.poke();
        } else if cancel || r.should_close() {
            self.elevate = None;
        }
    }

    /// The bar that offers a new version, and then the restart.
    fn update_bar(&mut self, ui: &mut egui::Ui) {
        let fill = Color32::from_rgba_unmultiplied(53, 132, 228, if ui.visuals().dark_mode { 60 } else { 36 });
        let show = self.update.is_some() || self.updated.is_some();
        if !show {
            return;
        }
        egui::Panel::top("update").frame(egui::Frame::new().fill(fill).inner_margin(Margin::symmetric(12, 6))).show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(v) = self.updated.clone() {
                    ui.label(format!("{APP_NAME} {v} is installed. Restart to use it."));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Later").clicked() {
                            self.updated = None;
                        }
                        if ui.button("Restart now").clicked() {
                            match update::restart() {
                                Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                                Err(e) => self.ctx.toast(format!("Could not restart: {e}")),
                            }
                        }
                    });
                } else if let Some(r) = self.update.clone() {
                    ui.label(format!("{APP_NAME} {} is available (you have {}).", r.version, env!("CARGO_PKG_VERSION")));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(!self.updating, egui::Button::new("Not now")).clicked() {
                            self.update = None;
                        }
                        if ui.button("What's new").clicked() {
                            update::open_url(&r.page);
                        }
                        if update::appimage().is_some() && r.asset.is_some() {
                            if self.updating {
                                ui.spinner();
                                ui.label("Downloading…");
                            } else if ui.button("Update").clicked() {
                                self.updating = true;
                                update::install(r.clone(), self.ctx.tx.clone(), self.ctx.waker());
                            }
                        } else if ui.button("Download").clicked() {
                            update::open_url(update::RELEASES_PAGE);
                        }
                    });
                }
            });
        });
    }

    /// Says so when a reader has stopped delivering, instead of showing old numbers as current.
    fn stale_bar(&mut self, ui: &mut egui::Ui) {
        if self.paused {
            return;
        }
        let stale = self.shared.stale();
        if stale.is_empty() {
            return;
        }
        let text = match stale.iter().find(|(src, _)| *src == sys::Source::Sampler) {
            // without the sampler nothing on screen is current
            Some((_, age)) => {
                let stage = self.shared.stage();
                let waiting = if stage.is_empty() { String::new() } else { format!(" Still waiting to read {stage}.") };
                format!("These numbers are {} seconds old.{waiting}", age.as_secs())
            }
            None => stale
                .iter()
                .map(|(src, age)| format!("{} numbers are {} seconds old", src.label(), age.as_secs()))
                .collect::<Vec<_>>()
                .join(" · "),
        };
        let fill = Color32::from_rgba_unmultiplied(229, 165, 10, if ui.visuals().dark_mode { 70 } else { 60 });
        egui::Panel::top("stale").frame(egui::Frame::new().fill(fill).inner_margin(Margin::symmetric(12, 6))).show(ui, |ui| {
            ui.label(text);
        });
    }

    /// The answer to "Check for updates": a spinner, then what was found.
    fn update_check_dialog(&mut self, ctx: &egui::Context) {
        let Some(state) = self.update_check.clone() else { return };
        let current = env!("CARGO_PKG_VERSION");
        let mut close = false;
        let r = egui::Modal::new(egui::Id::unique("update-check")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(RichText::new("Updates").font(FontId::new(18.0, heavy())));
            ui.add_space(8.0);
            match &state {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking GitHub for a new version…");
                    });
                }
                Some(Ok(r)) if update::is_newer(&r.version, current) => {
                    ui.label(RichText::new(format!("{APP_NAME} {} is available.", r.version)).font(FontId::new(16.0, bold())));
                    ui.label(RichText::new(format!("You have {current}.")).color(dim(ui)));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if update::appimage().is_some() && r.asset.is_some() {
                            if ui.button("Update now").clicked() && !self.updating {
                                self.updating = true;
                                self.update = Some(r.clone());
                                update::install(r.clone(), self.ctx.tx.clone(), self.ctx.waker());
                                close = true;
                            }
                        } else if ui.button("Download").on_hover_text("This copy isn't an AppImage, so it can't replace itself").clicked() {
                            update::open_url(update::RELEASES_PAGE);
                        }
                        if ui.button("What's new").clicked() {
                            update::open_url(&r.page);
                        }
                    });
                }
                Some(Ok(r)) => {
                    ui.label(RichText::new("You have the latest version.").font(FontId::new(16.0, bold())));
                    ui.label(RichText::new(format!("{APP_NAME} {current} (latest release: {})", r.version)).color(dim(ui)));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new("Could not check for updates.").font(FontId::new(16.0, bold())));
                    ui.add(egui::Label::new(RichText::new(e).color(dim(ui))).wrap());
                    ui.add_space(6.0);
                    if ui.link("Open the releases page").clicked() {
                        update::open_url(update::RELEASES_PAGE);
                    }
                }
            }
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.button("Close").clicked()).inner
        });
        if close || r.inner || r.should_close() {
            self.update_check = None;
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.show_shortcuts {
            let r = egui::Modal::new(egui::Id::unique("shortcuts")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new("Keyboard shortcuts").font(FontId::new(18.0, heavy())));
                ui.add_space(8.0);
                egui::Grid::new("keys").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
                    for (k, what) in [
                        ("Ctrl+F", "Search apps or services"),
                        ("Ctrl+1 / 2 / 3", "Switch tab"),
                        ("Delete", "Stop the selected app or process"),
                        ("Shift+Delete", "Force stop it"),
                        ("Ctrl+I", "Details"),
                        ("Ctrl+Q", "Quit"),
                    ] {
                        ui.label(what);
                        ui.label(RichText::new(k).color(dim(ui)));
                        ui.end_row();
                    }
                });
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.button("Close").clicked()).inner
            });
            if r.inner || r.should_close() {
                self.show_shortcuts = false;
            }
        }
        if self.show_about {
            let r = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new(egui::include_image!("../data/io.github.TaskCenter.svg")).fit_to_exact_size(Vec2::splat(96.0)));
                    ui.label(RichText::new(APP_NAME).font(FontId::new(22.0, heavy())));
                    ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(dim(ui)));
                    ui.add_space(8.0);
                    ui.label(
                        "See what your computer is doing: processor, memory, disks, network and \
                         graphics card, every app and process, and the system services.",
                    );
                    ui.add_space(6.0);
                    ui.label(RichText::new("Written in Rust with egui · GPL-3.0-or-later").color(dim(ui)));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        // centre the three links
                        let w = 290.0;
                        ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                        for (label, url) in [("GitHub page", update::HOME_PAGE), ("Releases", update::RELEASES_PAGE), ("Report a problem", update::ISSUES_PAGE)] {
                            if ui.link(label).on_hover_text(url).clicked() {
                                update::open_url(url);
                            }
                        }
                    });
                    ui.add_space(8.0);
                    ui.button("Close").clicked()
                })
                .inner
            });
            if r.inner || r.should_close() {
                self.show_about = false;
            }
        }
    }

    /// TASK_CENTER_SHOT=/path.png: save a picture of the window after a few seconds and quit
    /// (used to check the look without disturbing the desktop).
    fn self_screenshot(&mut self, ctx: &egui::Context) {
        let Ok(path) = std::env::var("TASK_CENTER_SHOT") else { return };
        if self.shot_requested {
            return;
        }
        // TASK_CENTER_SHOT_AFTER=<seconds>: wait longer, so the graphs have some history
        let wait = std::env::var("TASK_CENTER_SHOT_AFTER").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
        if self.started.elapsed() < Duration::from_secs(wait) {
            ctx.request_repaint_after(Duration::from_millis(200));
            return;
        }
        self.shot_requested = true;
        let c = ctx.clone();
        ctx.request_screenshot(move |img| {
            let (w, h) = (img.size[0] as u32, img.size[1] as u32);
            let mut buf = Vec::with_capacity((w * h * 4) as usize);
            for p in &img.pixels {
                buf.extend_from_slice(&p.to_srgba_unmultiplied());
            }
            if let Some(im) = image::RgbaImage::from_raw(w, h, buf) {
                let _ = im.save(&path);
            }
            c.send_viewport_cmd(egui::ViewportCommand::Close);
            c.request_repaint();
        });
        ctx.request_repaint();
    }

    fn toasts_ui(&self, ctx: &egui::Context) {
        // running actions: a spinner pill at the bottom, the latest message above it
        let busy = self.ctx.pending.texts();
        let lift = if busy.is_empty() { 0.0 } else { 52.0 };
        if let Some(text) = busy.last() {
            let more = if busy.len() > 1 { format!("  (+{} more)", busy.len() - 1) } else { String::new() };
            egui::Area::new(egui::Id::unique("busy"))
                .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -24.0))
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(ACCENT)
                        .shadow(egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(90) })
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::symmetric(18, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(16.0).color(Color32::WHITE));
                                ui.label(RichText::new(format!("{text}{more}")).color(Color32::WHITE));
                            });
                        });
                });
        }
        if let Some((text, _)) = self.toasts.last() {
            let edge = Color32::from_white_alpha(40);
            egui::Area::new(egui::Id::unique("toast"))
                .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -24.0 - lift))
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(Color32::from_rgb(30, 30, 34))
                        .stroke(Stroke::new(1.0, edge))
                        .shadow(egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(110) })
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::symmetric(18, 10))
                        .show(ui, |ui| {
                            ui.label(RichText::new(text).color(Color32::WHITE));
                        });
                });
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}

impl eframe::App for TaskCenter {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.pull();
        // remember the window's size (not while maximized: then keep the size to go back to)
        // (the drawing area, in points: on Wayland the window's inner_rect is never known)
        let (size, maximized) = ctx.input(|i| (Some(i.viewport_rect().size()), i.viewport().maximized));
        if let Some(m) = maximized {
            self.maximized = m;
        }
        if let Some(sz) = size.filter(|_| !self.maximized).filter(|s| s.x >= 200.0 && s.y >= 200.0) {
            self.window = Some([sz.x.round(), sz.y.round()]);
        }
        // sorting, tabs, expanded rows…: saved a moment after they change
        if self.saved_at.elapsed() > Duration::from_secs(2) {
            self.saved_at = Instant::now();
            self.save_settings();
        }
        self.shortcuts(&ctx);
        if self.tab == Tab::Performance && !self.paused {
            // keep drawing so the graphs glide smoothly between samples
            ctx.request_repaint();
        }
        let header_fill = if ui.visuals().dark_mode { Color32::from_rgb(46, 46, 50) } else { Color32::WHITE };
        egui::Panel::top("header")
            .exact_size(48.0)
            .frame(egui::Frame::new().fill(header_fill).stroke(Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)))
            .show(ui, |ui| self.header(ui));
        self.update_bar(ui);
        self.stale_bar(ui);
        if !self.paused {
            // a new sample normally redraws the window; this notices when none comes
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if self.check_updates && self.last_update_check.is_none_or(|t| t.elapsed() > Duration::from_secs(12 * 3600)) {
            self.last_update_check = Some(Instant::now());
            update::check(true, self.ctx.tx.clone(), self.ctx.waker());
        }
        if self.search_open && self.tab != Tab::Performance {
            egui::Panel::top("search")
                .frame(egui::Frame::new().fill(header_fill).inner_margin(Margin::symmetric(12, 8)))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut self.search)
                                .hint_text("Search by name or process ID")
                                .desired_width(360.0),
                        );
                        if !r.has_focus() && self.search.is_empty() {
                            r.request_focus();
                        }
                    });
                });
        }
        let panel_fill = ui.visuals().panel_fill;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(panel_fill))
            .show(ui, |ui| match self.snap.clone() {
                None => {
                    ui.centered_and_justified(|ui| ui.spinner());
                }
                Some(snap) => match self.tab {
                    Tab::Performance => {
                        self.perf.smart_busy = self.ctx.pending.any_starting_with("smart:");
                        self.perf.slots_busy = self.ctx.pending.is_busy("slots");
                        self.perf.ui(ui, &snap, &self.info);
                        if let Some(disk) = self.perf.smart_request.take() {
                            actions::read_smart(disk, &self.ctx.pending, self.ctx.tx.clone(), self.ctx.waker());
                        }
                        if self.perf.slots_request.replace(false) {
                            actions::read_slots(&self.ctx.pending, self.ctx.tx.clone(), self.ctx.waker());
                        }
                    }
                    Tab::Apps => self.apps.ui(ui, &snap, &self.search, &self.ctx),
                    Tab::Services => self.services.ui(ui, &snap, &self.search, &self.ctx),
                },
            });
        self.dialogs(&ctx);
        self.update_check_dialog(&ctx);
        self.password_dialog(&ctx);
        self.apps.dialogs(&ctx, &self.ctx);
        self.services.dialogs(&ctx, &self.ctx);
        self.toasts_ui(&ctx);
        self.self_screenshot(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_settings();
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn load_font(paths: &[&str]) -> Option<Vec<u8>> {
    paths.iter().find_map(|p| std::fs::read(p).ok())
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let regular = load_font(&[
        "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
        "/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/cantarell/Cantarell-VF.otf",
        "/usr/share/fonts/abattis-cantarell-vf-fonts/Cantarell-VF.otf",
    ]);
    let mut make = |key: &str, weight: f32| {
        if let Some(bytes) = &regular {
            let mut tweak = egui::FontTweak::default();
            tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", weight)]);
            fonts.font_data.insert(key.into(), Arc::new(FontData::from_owned(bytes.clone()).tweak(tweak)));
        }
    };
    make("ui-regular", 400.0);
    make("ui-bold", 700.0);
    make("ui-heavy", 800.0);
    let fallbacks: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let family = |main: &str| {
        let mut v = vec![];
        if regular.is_some() {
            v.push(main.to_string());
        }
        v.extend(fallbacks.iter().cloned());
        v
    };
    fonts.families.insert(FontFamily::Proportional, family("ui-regular"));
    fonts.families.insert(bold(), family("ui-bold"));
    fonts.families.insert(heavy(), family("ui-heavy"));
    ctx.set_fonts(fonts);
}

fn adw_visuals(dark: bool) -> egui::Visuals {
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let (fg, window, view, card, btn, btn_hover, btn_active, border) = if dark {
        (
            Color32::from_rgb(255, 255, 255),
            Color32::from_rgb(34, 34, 38),
            Color32::from_rgb(29, 29, 32),
            Color32::from_rgb(54, 54, 58),
            Color32::from_rgba_unmultiplied(255, 255, 255, 26),
            Color32::from_rgba_unmultiplied(255, 255, 255, 38),
            Color32::from_rgba_unmultiplied(255, 255, 255, 56),
            Color32::from_rgba_unmultiplied(255, 255, 255, 26),
        )
    } else {
        (
            Color32::from_rgba_unmultiplied(0, 0, 6, 204),
            Color32::from_rgb(250, 250, 251),
            Color32::from_rgb(255, 255, 255),
            Color32::from_rgb(255, 255, 255),
            Color32::from_rgba_unmultiplied(0, 0, 6, 18),
            Color32::from_rgba_unmultiplied(0, 0, 6, 28),
            Color32::from_rgba_unmultiplied(0, 0, 6, 44),
            Color32::from_rgba_unmultiplied(0, 0, 6, 26),
        )
    };
    v.panel_fill = window;
    v.window_fill = card;
    v.extreme_bg_color = view;
    v.text_edit_bg_color = Some(btn);
    v.faint_bg_color = if dark { Color32::from_rgb(40, 40, 44) } else { Color32::from_rgb(244, 244, 246) };
    v.override_text_color = Some(fg);
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(12);
    v.window_stroke = Stroke::new(1.0, border);
    v.selection.bg_fill = Color32::from_rgba_unmultiplied(53, 132, 228, if dark { 90 } else { 60 });
    v.selection.stroke = Stroke::new(1.0, fg);
    v.hyperlink_color = ACCENT;
    v.striped = false;
    let w = &mut v.widgets;
    for (wv, fill) in [
        (&mut w.inactive, btn),
        (&mut w.hovered, btn_hover),
        (&mut w.active, btn_active),
        (&mut w.open, btn_active),
    ] {
        wv.weak_bg_fill = fill;
        wv.bg_fill = fill;
        wv.bg_stroke = Stroke::NONE;
        wv.corner_radius = CornerRadius::same(8);
        wv.fg_stroke = Stroke::new(1.0, fg);
        wv.expansion = 0.0;
    }
    w.noninteractive.bg_stroke = Stroke::new(1.0, border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, fg);
    w.noninteractive.corner_radius = CornerRadius::same(8);
    v
}

fn setup_style(ctx: &egui::Context) {
    ctx.set_visuals_of(Theme::Dark, adw_visuals(true));
    ctx.set_visuals_of(Theme::Light, adw_visuals(false));
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = Vec2::new(12.0, 6.0);
        s.spacing.item_spacing = Vec2::new(8.0, 6.0);
        s.spacing.interact_size.y = 32.0;
        s.text_styles.insert(TextStyle::Body, FontId::proportional(14.5));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(14.5));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(12.5));
        s.text_styles.insert(TextStyle::Heading, FontId::new(26.0, heavy()));
        // labels are for reading, not selecting; clickable things show a hand
        s.interaction.selectable_labels = false;
        s.interaction.multi_widget_text_select = false;
        s.visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
        s.animation_time = 0.08;
    });
    ctx.set_theme(egui::ThemePreference::System);
}

/// `task-center --self-test`: checks the data readers and the actions without a window.
fn self_test() {
    let info = Arc::new(sys::load_static());
    println!("cpu: {} ({} threads)", info.cpu.model, info.cpu.threads);
    println!("disks: {:?}", info.disks.iter().map(|d| &d.name).collect::<Vec<_>>());
    println!("nics: {:?}", info.nics.iter().map(|d| &d.name).collect::<Vec<_>>());
    println!("gpus: {:?}", info.gpus.iter().map(|d| &d.name).collect::<Vec<_>>());
    let shared = sys::start(info, || {}, 500);
    std::thread::sleep(Duration::from_millis(1300));
    let snap = shared.latest.lock().unwrap().clone().expect("snapshot");
    println!(
        "snapshot #{}: cpu {:.1}%, mem {}, {} processes, {} system + {} user services, {} fans",
        snap.seq, snap.cpu.total, util::fmt_bytes(snap.mem.used), snap.procs.len(),
        snap.services_system.len(), snap.services_user.len(), snap.fans.len()
    );
    let t0 = Instant::now();
    let snap2 = {
        std::thread::sleep(Duration::from_millis(600));
        shared.latest.lock().unwrap().clone().expect("snapshot")
    };
    println!("second snapshot #{} ({} ms wait)", snap2.seq, t0.elapsed().as_millis());
    let mut on_gpu: Vec<_> = snap2.procs.iter().filter(|p| p.per_gpu.iter().any(|g| g.0 > 0.0 || g.1 > 0.0)).collect();
    on_gpu.sort_by(|a, b| b.gpu_mem.partial_cmp(&a.gpu_mem).unwrap());
    for p in on_gpu.iter().take(8) {
        let cols: Vec<String> = p.per_gpu.iter().map(|(u, m)| format!("{u:.0}% {}", util::fmt_bytes(*m))).collect();
        println!("  gpu use: {} ({}) -> {}", p.name, p.pid, cols.join(" | "));
    }
    // hotplug: start with one disk and one network card missing, then sync to the real list
    let full = snap2.info.clone();
    let mut reduced = (*full).clone();
    reduced.disks.pop();
    reduced.nics.pop();
    let mut p = perf::Perf::new(&reduced);
    let before = p.device_keys();
    p.sync(&full);
    let after = p.device_keys();
    println!("hotplug: {} devices -> {} after sync; added {:?}", before.len(), after.len(),
        after.iter().filter(|k| !before.contains(k)).collect::<Vec<_>>());
    p.sync(&reduced);
    println!("hotplug: back to {} after removal", p.device_keys().len());
    let names: Vec<String> = snap2.info.disks.iter().map(|d| d.name.clone()).collect();
    for m in &snap2.info.modules {
        println!("module slot {} ({}): {} {} {} {} {} · {:?} MT/s · profile {:?}", m.position, m.dev, util::fmt_bytes(m.size as f64), m.kind, m.form, m.maker, m.part, m.jedec_mts, m.profile);
    }
    let report = health::read_all(&names);
    println!("udisks: {}", report.udisks);
    for (name, h) in report.disks {
        println!("health {name}: {} {:?}", h.summary(), h.facts);
    }
    let mut apps = apps::Apps::new(vec![]);
    apps.ingest(&snap2);
    for line in apps.summary() {
        println!("  {line}");
    }
    let mut child = std::process::Command::new("sleep").arg("1000").spawn().expect("sleep");
    let pid = child.id() as i32;
    let pid = &[(pid, sys::start_ticks(pid).unwrap_or(0))];
    println!("SIGSTOP -> {:?}", actions::signal(pid, libc::SIGSTOP));
    std::thread::sleep(Duration::from_millis(200));
    let state = std::fs::read_to_string(format!("/proc/{}/stat", pid[0].0)).unwrap_or_default();
    println!("state after SIGSTOP: {}", state.rsplit(") ").next().unwrap_or("").chars().next().unwrap_or('?'));
    println!("SIGCONT -> {:?}", actions::signal(pid, libc::SIGCONT));
    println!("SIGTERM -> {:?}", actions::signal(pid, libc::SIGTERM));
    println!("sleep exit: {:?}", child.wait());
    println!("signal pid 1 -> {:?}", actions::signal(&[(1, sys::start_ticks(1).unwrap_or(0))], 0));
    // TASK_CENTER_TEST_CONTAINER=<engine>:<id>: stop that (throwaway!) container the way the Stop button does
    if let Some((engine, id)) = std::env::var("TASK_CENTER_TEST_CONTAINER").ok().and_then(|v| {
        let (e, id) = v.split_once(':')?;
        Some((if e.eq_ignore_ascii_case("docker") { "Docker" } else { "Podman" }, id.to_string()))
    }) {
        let (tx, rx) = channel();
        let t = actions::Target { key: String::new(), name: id.clone(), pids: vec![], container: Some((engine, id)) };
        actions::act(t, libc::SIGTERM, &actions::Pending::default(), tx, || {});
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(Msg::Toast(t)) => println!("container stop: {t}"),
            Ok(Msg::NeedPassword(e)) => println!("container stop: needs password for {:?}", e.argv),
            _ => println!("container stop: no answer"),
        }
    }
    {
        // signal 0 to init only checks permission: it must end in a password request (or work with sudo -n)
        let (tx, rx) = channel();
        actions::act(
            actions::Target { key: String::new(), name: "systemd".into(), pids: vec![(1, sys::start_ticks(1).unwrap_or(0))], container: None },
            0,
            &actions::Pending::default(),
            tx,
            || {},
        );
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(Msg::Toast(t)) => println!("root process: {t}"),
            Ok(Msg::NeedPassword(e)) => println!("root process: asks for the sudo password to run {:?}", e.argv),
            _ => println!("root process: no answer"),
        }
    }
    println!("latest release: {:?}", update::latest().map(|r| r.version));
    let (tx, rx) = channel();
    actions::control_service("does-not-exist-xyz.service".into(), true, "StartUnit", &actions::Pending::default(), tx.clone(), || {});
    if let Ok(Msg::Toast(t)) = rx.recv_timeout(Duration::from_secs(10)) {
        println!("service error path: {t}");
    }
    actions::load_service_details("dbus-broker.service".into(), false, tx, || {});
    if let Ok(Msg::ServiceDetails { props, log, .. }) = rx.recv_timeout(Duration::from_secs(10)) {
        println!("details: {props:?} / log {} chars", log.len());
    }
    shared.stop.store(true, Ordering::Relaxed);
}

fn main() -> eframe::Result {
    // window and taskbar icons on Wayland need the icon and .desktop file installed
    if std::env::args().all(|a| !matches!(a.as_str(), "--self-test" | "--update" | "--version")) {
        if let Err(e) = actions::install_desktop_entry() {
            eprintln!("could not install the desktop entry: {e}");
        }
    }
    if std::env::args().any(|a| a == "--update") {
        std::process::exit(update::cli());
    }
    if std::env::args().any(|a| a == "--version") {
        println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if std::env::args().any(|a| a == "--self-test") {
        self_test();
        return Ok(());
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../data/icon-256.png")).ok();
    let settings = load_settings();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_NAME)
        .with_app_id(APP_ID)
        .with_inner_size(settings.window.unwrap_or([1280.0, 820.0]))
        .with_maximized(settings.maximized.unwrap_or(false))
        .with_min_inner_size([420.0, 400.0]);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(APP_NAME, options, Box::new(|cc| Ok(Box::new(TaskCenter::new(cc)))))
}
