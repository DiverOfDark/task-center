//! The usage graph: a rounded box with a scrolling grid and filled lines.

use std::collections::VecDeque;

use eframe::egui::{self, Color32, CornerRadius, Mesh, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, Vec2};

pub const HISTORY: usize = 60;

pub mod colors {
    use eframe::egui::Color32;
    pub const CPU: Color32 = Color32::from_rgb(53, 132, 228);
    pub const MEMORY: Color32 = Color32::from_rgb(145, 65, 172);
    pub const SWAP: Color32 = Color32::from_rgb(46, 194, 126);
    pub const DISK: Color32 = Color32::from_rgb(46, 194, 126);
    pub const DISK2: Color32 = Color32::from_rgb(38, 162, 105);
    pub const NET: Color32 = Color32::from_rgb(230, 97, 0);
    pub const GPU: Color32 = Color32::from_rgb(224, 27, 36);
    pub const VRAM: Color32 = Color32::from_rgb(192, 97, 203);
    pub const ENC: Color32 = Color32::from_rgb(38, 162, 105);
    pub const DEC: Color32 = Color32::from_rgb(97, 53, 131);
    pub const FAN: Color32 = Color32::from_rgb(152, 106, 68);
    pub const BATTERY: Color32 = Color32::from_rgb(46, 194, 126);
}

#[derive(Clone, Debug)]
pub struct History(pub VecDeque<f64>);

impl Default for History {
    fn default() -> Self {
        History(std::iter::repeat_n(0.0, HISTORY).collect())
    }
}

impl History {
    pub fn push(&mut self, v: f64) {
        if self.0.len() >= HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(if v.is_finite() { v } else { 0.0 });
    }
    pub fn max(&self) -> f64 {
        self.0.iter().cloned().fold(0.0, f64::max)
    }
}

pub struct Series<'a> {
    pub data: &'a History,
    pub color: Color32,
    pub dashed: bool,
}

pub struct GraphStyle {
    pub grid: bool,
    pub rows: usize,
    pub cols: usize,
    pub radius: u8,
}

impl Default for GraphStyle {
    fn default() -> Self {
        GraphStyle { grid: true, rows: 10, cols: 20, radius: 6 }
    }
}

/// Scale that fits the data, rounded up to a "nice" number so it doesn't jitter.
pub fn nice_max(series: &[Series], min_scale: f64) -> f64 {
    let top = series.iter().map(|s| s.data.max()).fold(min_scale, f64::max);
    if top <= 0.0 {
        return 1.0;
    }
    let exp = 10f64.powf(top.log10().floor());
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if top <= m * exp {
            return m * exp;
        }
    }
    top
}

fn with_alpha(c: Color32, a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (a * 255.0) as u8)
}

/// Draws the graph filling `size`. `t` is the time in samples (whole part: samples
/// taken so far, fraction: how far we are towards the next one), so the lines and
/// the grid glide to the left continuously instead of jumping once per sample.
pub fn graph(ui: &mut Ui, size: Vec2, series: &[Series], max: f64, style: &GraphStyle, t: f64) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    paint(ui, rect, series, max, style, t);
    resp
}

/// Eases a graph's scale towards `target`, so the lines don't jump when it changes.
pub fn smooth_max(ui: &Ui, id: impl std::hash::Hash + std::fmt::Debug, target: f64) -> f64 {
    let id = egui::Id::unique(("graph-scale", id));
    ui.ctx().animate_value_with_time(id, target as f32, 0.35) as f64
}

pub fn paint(ui: &Ui, rect: Rect, series: &[Series], max: f64, style: &GraphStyle, t: f64) {
    let phase = t.fract() as f32;
    // one sample is off-screen on the right and slides in as `phase` goes 0 -> 1
    let dstep = rect.width() / (HISTORY as f32 - 2.0);
    let painter = ui.painter_at(rect.expand(1.0));
    let main = series.first().map(|s| s.color).unwrap_or(Color32::GRAY);
    let cr = CornerRadius::same(style.radius);
    painter.rect_filled(rect, cr, with_alpha(main, 0.06));
    let inner = painter.with_clip_rect(rect.shrink(0.5));
    if style.grid && rect.height() > 20.0 {
        let gs = Stroke::new(1.0, with_alpha(main, 0.18));
        for i in 1..style.rows {
            let y = (rect.top() + rect.height() * i as f32 / style.rows as f32).round() + 0.5;
            inner.line_segment([Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)], gs);
        }
        let step = rect.width() / style.cols as f32;
        let shift = ((t % 1_000_000.0) as f32 * dstep) % step;
        let mut x = rect.width() - shift;
        while x > 0.0 {
            let xx = (rect.left() + x).round() + 0.5;
            inner.line_segment([Pos2::new(xx, rect.top()), Pos2::new(xx, rect.bottom())], gs);
            x -= step;
        }
    }
    let top = if max > 0.0 { max } else { 1.0 };
    for s in series {
        let n = s.data.0.len();
        if n < 2 {
            continue;
        }
        let first = HISTORY.saturating_sub(n) as f32;
        let pts: Vec<Pos2> = s
            .data
            .0
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let x = rect.left() + (first + i as f32 - phase) * dstep;
                let f = (v / top).clamp(0.0, 1.0) as f32;
                Pos2::new(x, rect.bottom() - f * rect.height())
            })
            .collect();
        if !s.dashed {
            let mut mesh = Mesh::default();
            let fill = with_alpha(s.color, 0.32);
            for w in pts.windows(2) {
                let base = mesh.vertices.len() as u32;
                mesh.colored_vertex(w[0], fill);
                mesh.colored_vertex(w[1], fill);
                mesh.colored_vertex(Pos2::new(w[1].x, rect.bottom()), fill);
                mesh.colored_vertex(Pos2::new(w[0].x, rect.bottom()), fill);
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base, base + 2, base + 3);
            }
            inner.add(Shape::mesh(mesh));
            inner.add(Shape::line(pts, Stroke::new(1.3, s.color)));
        } else {
            inner.extend(Shape::dashed_line(&pts, Stroke::new(1.3, s.color), 4.0, 3.0));
        }
    }
    painter.rect_stroke(rect, cr, Stroke::new(1.0, with_alpha(main, 0.9)), StrokeKind::Inside);
}

/// Horizontal stacked bar (memory composition): parts are (fraction, alpha).
pub fn bar(ui: &mut Ui, size: Vec2, color: Color32, parts: &[(f64, f32)]) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect.expand(1.0));
    let cr = CornerRadius::same(6);
    let clip = painter.with_clip_rect(rect);
    let mut x = rect.left();
    for (frac, alpha) in parts {
        let w = rect.width() * frac.clamp(0.0, 1.0) as f32;
        let r = Rect::from_min_max(Pos2::new(x, rect.top()), Pos2::new(x + w, rect.bottom()));
        clip.rect_filled(r, CornerRadius::ZERO, with_alpha(color, *alpha));
        x += w;
        if x < rect.right() - 1.0 {
            clip.line_segment([Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())], Stroke::new(1.0, color));
        }
    }
    painter.rect_stroke(rect, cr, Stroke::new(1.0, color), StrokeKind::Inside);
}
