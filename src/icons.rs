//! Small line icons drawn with the painter, so they never depend on a font.

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Sidebar,
    Search,
    Menu,
    ChevronRight,
    ChevronDown,
    ChevronLeft,
    Stop,
    Close,
    Pause,
    Play,
    Info,
    Restart,
    Check,
    Gear,
    App,
    Collapse,
    Container,
    Square,
}

/// Paints `icon` centred in `rect` (about 16×16 points looks right).
pub fn paint(ui: &Ui, rect: Rect, icon: Icon, color: Color32) {
    let p = ui.painter();
    let c = rect.center();
    let s = rect.width().min(rect.height()) / 16.0;
    let st = Stroke::new(1.6 * s.max(0.8), color);
    let at = |x: f32, y: f32| pos2(c.x + x * s, c.y + y * s);
    match icon {
        Icon::Sidebar => {
            let r = Rect::from_center_size(c, vec2(14.0 * s, 12.0 * s));
            p.rect_stroke(r, CornerRadius::same((2.0 * s) as u8), st, StrokeKind::Middle);
            let side = Rect::from_min_max(r.min, pos2(r.min.x + 5.0 * s, r.max.y));
            p.rect_filled(side, CornerRadius::same((2.0 * s) as u8), color);
        }
        Icon::Search => {
            p.circle_stroke(at(-1.5, -1.5), 4.5 * s, st);
            p.line_segment([at(1.8, 1.8), at(6.0, 6.0)], Stroke::new(2.0 * s, color));
        }
        Icon::Menu => {
            for y in [-5.0, 0.0, 5.0] {
                p.circle_filled(at(0.0, y), 1.6 * s, color);
            }
        }
        Icon::ChevronRight => {
            p.add(Shape::line(vec![at(-2.0, -4.5), at(2.5, 0.0), at(-2.0, 4.5)], st));
        }
        Icon::ChevronLeft => {
            p.add(Shape::line(vec![at(2.0, -4.5), at(-2.5, 0.0), at(2.0, 4.5)], st));
        }
        Icon::ChevronDown => {
            p.add(Shape::line(vec![at(-4.5, -2.0), at(0.0, 2.5), at(4.5, -2.0)], st));
        }
        Icon::Stop => {
            p.circle_stroke(c, 6.0 * s, st);
            p.rect_filled(Rect::from_center_size(c, vec2(5.0 * s, 5.0 * s)), CornerRadius::same(1), color);
        }
        Icon::Square => {
            p.rect_filled(Rect::from_center_size(c, vec2(9.0 * s, 9.0 * s)), CornerRadius::same((1.5 * s) as u8), color);
        }
        Icon::Close => {
            p.line_segment([at(-4.5, -4.5), at(4.5, 4.5)], st);
            p.line_segment([at(4.5, -4.5), at(-4.5, 4.5)], st);
        }
        Icon::Pause => {
            p.rect_filled(Rect::from_center_size(at(-2.5, 0.0), vec2(3.0 * s, 11.0 * s)), CornerRadius::same(1), color);
            p.rect_filled(Rect::from_center_size(at(2.5, 0.0), vec2(3.0 * s, 11.0 * s)), CornerRadius::same(1), color);
        }
        Icon::Play => {
            p.add(Shape::convex_polygon(vec![at(-3.5, -5.5), at(5.5, 0.0), at(-3.5, 5.5)], color, Stroke::NONE));
        }
        Icon::Info => {
            p.circle_stroke(c, 6.5 * s, st);
            p.circle_filled(at(0.0, -3.0), 1.1 * s, color);
            p.line_segment([at(0.0, -0.5), at(0.0, 3.8)], st);
        }
        Icon::Restart => {
            let pts: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let a = -0.6 + i as f32 / 20.0 * 4.9;
                    at(5.5 * a.cos(), 5.5 * a.sin())
                })
                .collect();
            let end = *pts.first().unwrap();
            p.add(Shape::line(pts, st));
            p.add(Shape::convex_polygon(vec![end + vec2(-3.5, -1.0) * s, end + vec2(1.5, -3.5) * s, end + vec2(1.0, 1.5) * s], color, Stroke::NONE));
        }
        Icon::Check => {
            p.add(Shape::line(vec![at(-5.0, 0.5), at(-1.5, 4.0), at(5.0, -4.0)], st));
        }
        Icon::Gear => {
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::TAU / 8.0;
                p.line_segment([at(4.0 * a.cos(), 4.0 * a.sin()), at(6.5 * a.cos(), 6.5 * a.sin())], Stroke::new(2.4 * s, color));
            }
            p.circle_stroke(c, 4.0 * s, st);
            p.circle_filled(c, 1.5 * s, color);
        }
        Icon::App => {
            let r = Rect::from_center_size(c, vec2(13.0 * s, 13.0 * s));
            p.rect_stroke(r, CornerRadius::same((3.0 * s) as u8), st, StrokeKind::Middle);
            p.line_segment([pos2(r.min.x, r.min.y + 4.0 * s), pos2(r.max.x, r.min.y + 4.0 * s)], st);
        }
        Icon::Container => {
            // a box seen from the front-top: a hexagon with the three inner edges
            let pts = [at(0.0, -7.0), at(6.0, -3.5), at(6.0, 3.5), at(0.0, 7.0), at(-6.0, 3.5), at(-6.0, -3.5)];
            p.add(Shape::closed_line(pts.to_vec(), st));
            p.line_segment([at(-6.0, -3.5), at(0.0, 0.0)], st);
            p.line_segment([at(6.0, -3.5), at(0.0, 0.0)], st);
            p.line_segment([at(0.0, 0.0), at(0.0, 7.0)], st);
        }
        Icon::Collapse => {
            let r = Rect::from_center_size(c, vec2(12.0 * s, 12.0 * s));
            p.rect_stroke(r, CornerRadius::same((2.5 * s) as u8), st, StrokeKind::Middle);
            p.line_segment([at(-3.0, 0.0), at(3.0, 0.0)], st);
        }
    }
}

/// A button with an icon on the left and a label.
pub fn button(ui: &mut Ui, icon: Icon, label: &str, enabled: bool) -> Response {
    let text = if label.is_empty() { String::new() } else { format!("      {label}") };
    let min = if label.is_empty() { Vec2::splat(34.0) } else { Vec2::new(0.0, 34.0) };
    let resp = ui.add_enabled(enabled, egui::Button::new(RichText::new(text)).min_size(min));
    let color = if enabled { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
    let ir = if label.is_empty() {
        Rect::from_center_size(resp.rect.center(), Vec2::splat(16.0))
    } else {
        Rect::from_center_size(pos2(resp.rect.left() + 20.0, resp.rect.center().y), Vec2::splat(15.0))
    };
    paint(ui, ir, icon, color);
    resp
}

/// A toggle-style icon-only button.
pub fn toggle(ui: &mut Ui, icon: Icon, on: bool) -> Response {
    let resp = ui.add(egui::Button::new("").selected(on).min_size(Vec2::splat(34.0)));
    let color = ui.visuals().text_color();
    paint(ui, Rect::from_center_size(resp.rect.center(), Vec2::splat(16.0)), icon, color);
    resp
}

/// A small frameless icon you can click (tree expanders).
pub fn small(ui: &mut Ui, icon: Icon, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
    paint(ui, Rect::from_center_size(rect.center(), Vec2::splat(12.0)), icon, color);
    resp
}

/// A non-interactive icon of the given size.
pub fn show(ui: &mut Ui, icon: Icon, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint(ui, rect, icon, color);
}
