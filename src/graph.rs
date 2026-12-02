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

/// One sample more than is drawn across the graph is kept: while the graph
/// catches up after a sample that came early, the oldest one is still in view.
const KEPT: usize = HISTORY + 1;

impl Default for History {
    fn default() -> Self {
        History(std::iter::repeat_n(0.0, KEPT).collect())
    }
}

impl History {
    pub fn push(&mut self, v: f64) {
        if self.0.len() >= KEPT {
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

/// Where a graph is in time, so the lines and the grid glide to the left
/// continuously instead of jumping once per sample.
#[derive(Clone, Copy, Debug)]
pub struct Scroll {
    /// the time in samples, for the grid: only ever grows, without jumps
    pub pos: f64,
    /// how far the newest sample has slid in: 0 -> 1 from one sample to the next,
    /// below 0 while catching up after a sample that came early
    pub phase: f32,
}

/// Paces the scrolling between samples. Times are in seconds since the app started.
pub struct Glide {
    /// samples so far
    ticks: u64,
    /// the expected time from one sample to the next
    gap: f64,
    /// when the newest sample came (None: not yet, or paused since)
    arrived: Option<f64>,
    /// how far the newest sample has slid in, 0 -> 1
    phase: f64,
    /// how far (in samples) the picture is behind `phase`: a sample that came before the last
    /// one had slid in all the way is caught up with smoothly instead of in one jump
    lag: f64,
    last_frame: f64,
    /// a new update speed, to use from the next sample on
    new_pace: Option<f64>,
}

impl Glide {
    pub fn new(pace: f64) -> Self {
        Glide { ticks: 0, gap: pace, arrived: None, phase: 0.0, lag: 0.0, last_frame: 0.0, new_pace: None }
    }

    /// The update speed was changed. The step under way keeps its pace (or it would leap);
    /// the next sample starts the new one at once, not eased in over several samples.
    pub fn set_pace(&mut self, pace: f64) {
        self.new_pace = Some(pace);
    }

    /// A new sample came. `pace` is the update speed that was asked for.
    pub fn sample(&mut self, now: f64, pace: f64) {
        if let Some(prev) = self.arrived {
            let gap = now - prev;
            self.phase = (gap / self.gap.max(0.1)).min(1.0);
            // The measured time between samples, eased so one late sample doesn't jerk the speed.
            // A sample that was asked for early (a new speed, another tab) says nothing about the pace.
            if gap >= pace * 0.5 {
                self.gap = self.gap * 0.7 + gap.clamp(0.1, 10.0) * 0.3;
            }
        }
        if let Some(pace) = self.new_pace.take() {
            self.gap = pace;
        }
        // what the last step hadn't scrolled yet is still to do
        self.lag = (self.lag + 1.0 - self.phase).min(1.0);
        self.phase = 0.0;
        self.ticks += 1;
        self.arrived = Some(now);
    }

    /// Once per drawn frame: where the graphs are now.
    pub fn frame(&mut self, now: f64, paused: bool) -> Scroll {
        let dt = (now - self.last_frame).max(0.0);
        self.last_frame = now;
        // catching up takes about a third of a step, a quarter of a second at most
        self.lag *= (-dt / (self.gap * 0.1).clamp(0.03, 0.08)).exp();
        if paused {
            // the time spent paused is not a gap between samples
            self.arrived = None;
        } else if let Some(a) = self.arrived {
            self.phase = ((now - a) / self.gap.max(0.1)).min(1.0);
        }
        let phase = self.phase - self.lag;
        Scroll { pos: self.ticks as f64 + phase, phase: phase as f32 }
    }
}

/// Draws the graph filling `size`.
pub fn graph(ui: &mut Ui, size: Vec2, series: &[Series], max: f64, style: &GraphStyle, t: Scroll) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    paint(ui, rect, series, max, style, t);
    resp
}

/// Eases a graph's scale towards `target`, so the lines don't jump when it changes.
pub fn smooth_max(ui: &Ui, id: impl std::hash::Hash + std::fmt::Debug, target: f64) -> f64 {
    let id = egui::Id::unique(("graph-scale", id));
    ui.ctx().animate_value_with_time(id, target as f32, 0.35) as f64
}

pub fn paint(ui: &Ui, rect: Rect, series: &[Series], max: f64, style: &GraphStyle, t: Scroll) {
    let phase = t.phase.clamp(-1.0, 1.0);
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
        let shift = ((t.pos.max(0.0) % 1_000_000.0) as f32 * dstep) % step;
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
        // the newest sample is always number HISTORY - 1; the extra, oldest one sits left of the graph
        let first = HISTORY as f32 - n as f32;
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

#[cfg(test)]
mod tests {
    use super::Glide;

    /// Runs the graphs at 60 frames a second, with samples at the given times (the pace changes
    /// at `change`, with an early sample right then, as the app does). Returns the largest
    /// forward step between two frames, in samples, and where the scroll ended.
    fn run(samples: &[f64], change: Option<(f64, f64)>, pace: f64, end: f64) -> (f64, f64) {
        let mut g = Glide::new(pace);
        let (mut pace, mut next, mut prev, mut worst, mut changed) = (pace, 0, f64::NAN, 0.0f64, false);
        let mut t = 0.0;
        while t < end {
            if let Some((_, new)) = change.filter(|c| !changed && t >= c.0) {
                changed = true;
                pace = new;
                g.set_pace(new);
            }
            while next < samples.len() && samples[next] <= t {
                g.sample(samples[next], pace);
                next += 1;
            }
            let pos = g.frame(t, false).pos;
            if !prev.is_nan() {
                assert!(pos >= prev - 1e-9, "scrolled backwards at {t}: {prev} -> {pos}");
                worst = worst.max(pos - prev);
            }
            prev = pos;
            t += 1.0 / 60.0;
        }
        (worst, prev)
    }

    #[test]
    fn steady_pace_is_smooth() {
        let samples: Vec<f64> = (0..20).map(|i| i as f64).collect();
        let (worst, end) = run(&samples[..], None, 1.0, 19.9);
        // one frame of a one-second step is 1/60 of a sample; the very first sample has nothing to follow
        assert!(worst < 0.3, "{worst}");
        assert!((end - 20.9).abs() < 0.1, "{end}");
    }

    #[test]
    fn faster_speed_does_not_jump() {
        // every 4 s, then (at 10 s, with an immediate sample) every half second
        let mut samples = vec![0.0, 4.0, 8.0, 10.0];
        samples.extend((1..=20).map(|i| 10.0 + i as f64 * 0.5));
        let (worst, _) = run(&samples, Some((10.0, 0.5)), 4.0, 19.9);
        // the old way jumped by most of a sample at every one of the next samples
        assert!(worst < 0.3, "{worst}");
    }

    #[test]
    fn slower_speed_keeps_moving() {
        // every half second, then (at 5 s, with an immediate sample) every 4 s
        let mut samples: Vec<f64> = (0..=10).map(|i| i as f64 * 0.5).collect();
        samples.extend([9.0, 13.0, 17.0]);
        let mut g = Glide::new(0.5);
        let mut pace = 0.5;
        let (mut next, mut t, mut at_7) = (0, 0.0, 0.0);
        while t < 8.5 {
            if t >= 5.0 && pace == 0.5 {
                pace = 4.0;
                g.set_pace(4.0);
            }
            while next < samples.len() && samples[next] <= t {
                g.sample(samples[next], pace);
                next += 1;
            }
            let phase = g.frame(t, false).phase;
            if t < 7.0 {
                at_7 = phase;
            }
            t += 1.0 / 60.0;
        }
        // two of the four seconds after the change: half way, not already at the end and waiting
        assert!((at_7 - 0.5).abs() < 0.1, "{at_7}");
    }
}

