//! Small widget kit for the home screens: rounded pill rows, a segmented control, big buttons.

use eframe::egui::{self, Align2, Color32, FontId, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, pos2, vec2};

pub const CANVAS: Color32 = Color32::from_rgb(237, 239, 243);
pub const ROW: Color32 = Color32::from_rgb(240, 241, 243);
pub const ROW_HOVER: Color32 = Color32::from_rgb(231, 233, 237);
pub const INK: Color32 = Color32::from_rgb(31, 33, 38);
pub const GRAY: Color32 = Color32::from_rgb(130, 137, 148);
pub const CORAL: Color32 = Color32::from_rgb(239, 110, 76);
pub const CORAL_HOVER: Color32 = Color32::from_rgb(226, 94, 60);
pub const GREEN: Color32 = Color32::from_rgb(61, 128, 89);
pub const RED: Color32 = Color32::from_rgb(190, 64, 52);
pub const BLUE: Color32 = Color32::from_rgb(70, 118, 232);
pub const BLUE_SOFT: Color32 = Color32::from_rgb(230, 238, 254);
pub const DISABLED: Color32 = Color32::from_rgb(208, 212, 219);

pub const CARD_WIDTH: f32 = 460.0;
pub const BUTTON_HEIGHT: f32 = 34.0;

#[derive(Clone, Copy)]
pub enum Glyph {
    Monitor,
    Mic,
    Voice,
    Check,
    Back,
    Gear,
    Play,
}

pub enum Trailing<'a> {
    None,
    Chevron,
    Pill(&'a str, Color32),
}

fn polyline(p: &Painter, points: Vec<Pos2>, color: Color32) {
    p.add(Shape::line(points, Stroke::new(2.2, color)));
}

pub fn draw_glyph(p: &Painter, c: Pos2, glyph: Glyph, color: Color32) {
    let s = Stroke::new(2.2, color);
    let at = |x: f32, y: f32| pos2(c.x + x, c.y + y);
    match glyph {
        Glyph::Monitor => {
            p.rect_stroke(Rect::from_min_max(at(-13.0, -11.0), at(13.0, 6.0)), 3.0, s, egui::StrokeKind::Middle);
            p.line_segment([at(0.0, 6.0), at(0.0, 11.0)], s);
            p.line_segment([at(-6.0, 11.0), at(6.0, 11.0)], s);
        }
        Glyph::Mic => {
            p.rect_stroke(Rect::from_min_max(at(-5.0, -13.0), at(5.0, 2.0)), 5.0, s, egui::StrokeKind::Middle);
            let arc = (0..=12).map(|i| {
                let t = std::f32::consts::PI * i as f32 / 12.0;
                at(9.0 * t.cos(), 1.0 + 9.0 * t.sin())
            });
            polyline(p, arc.collect(), color);
            p.line_segment([at(0.0, 10.0), at(0.0, 14.0)], s);
        }
        Glyph::Voice => {
            for (i, h) in [4.0, 9.0, 13.0, 8.0, 4.0].into_iter().enumerate() {
                let x = -10.0 + i as f32 * 5.0;
                p.line_segment([at(x, -h), at(x, h)], s);
            }
        }
        Glyph::Check => polyline(p, vec![at(-8.0, 0.0), at(-2.0, 6.0), at(9.0, -6.0)], color),
        Glyph::Back => {
            p.line_segment([at(9.0, 0.0), at(-9.0, 0.0)], s);
            polyline(p, vec![at(-1.0, -8.0), at(-9.0, 0.0), at(-1.0, 8.0)], color);
        }
        Glyph::Play => {
            p.add(Shape::convex_polygon(vec![at(-6.0, -9.0), at(-6.0, 9.0), at(9.0, 0.0)], color, Stroke::new(2.0, color)));
        }
        Glyph::Gear => {
            p.circle_stroke(c, 7.0, s);
            p.circle_filled(c, 2.2, color);
            for i in 0..8 {
                let t = std::f32::consts::TAU * i as f32 / 8.0;
                p.line_segment([at(9.0 * t.cos(), 9.0 * t.sin()), at(12.0 * t.cos(), 12.0 * t.sin())], s);
            }
        }
    }
}

/// Shorten `text` with an ellipsis so it fits `max_width`.
fn fit_text(p: &Painter, text: &str, font: &FontId, max_width: f32) -> String {
    let width = |t: &str| p.layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x;
    if width(text) <= max_width {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() && width(&format!("{}…", chars.iter().collect::<String>())) > max_width {
        chars.pop();
    }
    format!("{}…", chars.iter().collect::<String>())
}

/// A full-width rounded row: icon, label, and an optional chevron or status pill on the right.
pub fn row(ui: &mut Ui, glyph: Glyph, label: &str, trailing: Trailing) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 60.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, 20.0, if response.hovered() { ROW_HOVER } else { ROW });
    draw_glyph(p, pos2(rect.left() + 34.0, rect.center().y), glyph, INK);

    let mut right = rect.right() - 16.0;
    match trailing {
        Trailing::None => {}
        Trailing::Chevron => {
            let c = pos2(right - 8.0, rect.center().y);
            polyline(p, vec![pos2(c.x - 5.0, c.y - 2.5), pos2(c.x, c.y + 2.5), pos2(c.x + 5.0, c.y - 2.5)], GRAY);
            right -= 30.0;
        }
        Trailing::Pill(text, color) => {
            let galley = p.layout_no_wrap(text.to_string(), FontId::proportional(15.0), Color32::WHITE);
            let pill = Rect::from_min_max(pos2(right - galley.size().x - 26.0, rect.center().y - 16.0), pos2(right, rect.center().y + 16.0));
            p.rect_filled(pill, 11.0, color);
            p.galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);
            right = pill.left() - 12.0;
        }
    }
    let font = FontId::proportional(18.0);
    let text = fit_text(p, label, &font, right - (rect.left() + 64.0));
    p.text(pos2(rect.left() + 64.0, rect.center().y), Align2::LEFT_CENTER, text, font, INK);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A smaller row used for choices inside an opened picker.
pub fn choice(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
    let p = ui.painter();
    let fill = if selected { BLUE_SOFT } else if response.hovered() { ROW_HOVER } else { ROW };
    p.rect_filled(rect.shrink2(vec2(12.0, 0.0)), 14.0, fill);
    let font = FontId::proportional(16.0);
    let text = fit_text(p, label, &font, rect.width() - 100.0);
    p.text(pos2(rect.left() + 34.0, rect.center().y), Align2::LEFT_CENTER, text, font, INK);
    if selected {
        draw_glyph(p, pos2(rect.right() - 36.0, rect.center().y), Glyph::Check, BLUE);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The big call-to-action button.
pub fn primary_button(ui: &mut Ui, text: &str, fill: Color32, hover: Color32, enabled: bool) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 58.0), sense);
    let color = if !enabled { DISABLED } else if response.hovered() { hover } else { fill };
    ui.painter().rect_filled(rect, 29.0, color);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(20.0), Color32::WHITE);
    if enabled { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response }
}

/// The standard button. Use this everywhere a plain button is needed so they all look alike.
pub fn button<'a>(label: impl egui::IntoAtoms<'a>) -> egui::Button<'a> {
    egui::Button::new(label).min_size(vec2(0.0, BUTTON_HEIGHT)).corner_radius(8.0)
}

/// The standard button in the accent color, for the main action of a screen or card.
pub fn accent_button<'a>(label: &str) -> egui::Button<'a> {
    button(egui::RichText::new(label).strong().color(Color32::WHITE)).fill(BLUE)
}

/// Segmented control. Returns the index that was clicked.
pub fn segmented(ui: &mut Ui, items: &[(&str, bool)]) -> Option<usize> {
    let font = FontId::proportional(16.0);
    let widths: Vec<f32> = items
        .iter()
        .map(|(label, _)| ui.painter().layout_no_wrap(label.to_string(), font.clone(), INK).size().x + 32.0)
        .collect();
    let total = widths.iter().sum::<f32>() + 8.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, 44.0), Sense::hover());
    ui.painter().rect_filled(rect, 22.0, ROW);

    let mut clicked = None;
    let mut x = rect.left() + 4.0;
    for (i, ((label, selected), width)) in items.iter().zip(&widths).enumerate() {
        let item = Rect::from_min_size(pos2(x, rect.top() + 4.0), vec2(*width, 36.0));
        let response = ui.interact(item, ui.id().with(("segment", i)), Sense::click());
        if *selected {
            ui.painter().rect_filled(item, 18.0, Color32::WHITE);
        } else if response.hovered() {
            ui.painter().rect_filled(item, 18.0, ROW_HOVER);
        }
        ui.painter().text(item.center(), Align2::CENTER_CENTER, label, font.clone(), if *selected { INK } else { GRAY });
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            clicked = Some(i);
        }
        x += width;
    }
    clicked
}

pub fn icon_button(ui: &mut Ui, glyph: Glyph, tooltip: &str) -> Response {
    icon_button_enabled(ui, glyph, tooltip, true)
}

pub fn icon_button_enabled(ui: &mut Ui, glyph: Glyph, tooltip: &str, enabled: bool) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(40.0, 40.0), sense);
    if enabled && response.hovered() {
        ui.painter().circle_filled(rect.center(), 20.0, ROW);
    }
    draw_glyph(ui.painter(), rect.center(), glyph, if enabled { INK } else { DISABLED });
    let response = response.on_hover_text(tooltip);
    if enabled { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response }
}

pub fn logo(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
    ui.painter().rect_filled(rect, 11.0, BLUE);
    for i in 0..3 {
        let t = std::f32::consts::PI * i as f32 / 3.0;
        let d = vec2(t.cos(), t.sin()) * 11.0;
        ui.painter().line_segment([rect.center() - d, rect.center() + d], Stroke::new(3.0, Color32::WHITE));
    }
}

/// A selectable card with a title and a description, like a radio button.
pub fn option_card(ui: &mut Ui, selected: bool, title: &str, description: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 72.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, 18.0, if selected { BLUE_SOFT } else if response.hovered() { ROW_HOVER } else { ROW });
    if selected {
        p.rect_stroke(rect, 18.0, Stroke::new(2.0, BLUE), egui::StrokeKind::Inside);
    }
    let c = pos2(rect.right() - 30.0, rect.center().y);
    p.circle_stroke(c, 10.0, Stroke::new(2.0, if selected { BLUE } else { DISABLED }));
    if selected {
        p.circle_filled(c, 5.5, BLUE);
    }
    let text_width = rect.width() - 80.0;
    let title_font = FontId::proportional(17.0);
    let desc_font = FontId::proportional(13.5);
    let title = fit_text(p, title, &title_font, text_width);
    let description = fit_text(p, description, &desc_font, text_width);
    p.text(pos2(rect.left() + 20.0, rect.center().y - 11.0), Align2::LEFT_CENTER, title, title_font, INK);
    p.text(pos2(rect.left() + 20.0, rect.center().y + 12.0), Align2::LEFT_CENTER, description, desc_font, GRAY);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A full-width row with a title, a description, and an on/off switch.
pub fn toggle_row(ui: &mut Ui, title: &str, description: &str, on: &mut bool) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(ui.available_width(), 72.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let p = ui.painter();
    p.rect_filled(rect, 18.0, if response.hovered() { ROW_HOVER } else { ROW });
    let text_width = rect.width() - 100.0;
    let (title_font, desc_font) = (FontId::proportional(17.0), FontId::proportional(13.5));
    let (title, description) = (fit_text(p, title, &title_font, text_width), fit_text(p, description, &desc_font, text_width));
    p.text(pos2(rect.left() + 20.0, rect.center().y - 11.0), Align2::LEFT_CENTER, title, title_font, INK);
    p.text(pos2(rect.left() + 20.0, rect.center().y + 12.0), Align2::LEFT_CENTER, description, desc_font, GRAY);

    let track = Rect::from_center_size(pos2(rect.right() - 44.0, rect.center().y), vec2(46.0, 26.0));
    p.rect_filled(track, 13.0, if *on { GREEN } else { DISABLED });
    let knob_x = if *on { track.right() - 13.0 } else { track.left() + 13.0 };
    p.circle_filled(pos2(knob_x, track.center().y), 10.0, Color32::WHITE);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A centered white card on the page background.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let width = CARD_WIDTH.min(ui.available_width() - 32.0).max(280.0);
    ui.vertical_centered(|ui| {
        egui::Frame::new()
            .fill(Color32::WHITE)
            .corner_radius(30.0)
            .inner_margin(24.0)
            .stroke(Stroke::new(1.0, Color32::from_rgb(226, 229, 234)))
            .shadow(egui::Shadow { offset: [0, 10], blur: 32, spread: 0, color: Color32::from_black_alpha(26) })
            .show(ui, |ui| {
                ui.set_width(width - 48.0);
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), add).inner
            })
            .inner
    })
    .inner
}

pub fn section(ui: &mut Ui, text: &str) {
    ui.add_space(14.0);
    ui.label(egui::RichText::new(text).size(13.0).strong().color(GRAY));
    ui.add_space(6.0);
}

/// A rounded text field for API keys and the like.
pub fn field(ui: &mut Ui, value: &mut String, hint: &str, secret: bool) -> Response {
    ui.add(
        egui::TextEdit::singleline(value)
            .password(secret)
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(14, 12))
            .font(FontId::proportional(16.0)),
    )
}
