//! Small shared widgets built from theme tokens.

use egui::{Button, Frame, Margin, Response, RichText, Stroke, Ui, Vec2};

use super::{fonts, theme};

/// Panel frame with the given fill and 12 px padding.
pub fn panel_frame(fill: egui::Color32) -> Frame {
    Frame::new()
        .fill(fill)
        .inner_margin(Margin::same(theme::SP_12 as i8))
        .stroke(Stroke::new(1.0, theme::BORDER))
}

/// 11 px uppercase section header in muted text.
pub fn section_header(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text.to_uppercase())
            .text_style(theme::label_style())
            .color(theme::TEXT_MUTED),
    );
}

/// Primary (accent-filled) button, 600 weight.
pub fn primary_button(ui: &mut Ui, text: &str, height: f32) -> Response {
    ui.add(
        Button::new(
            RichText::new(text)
                .family(fonts::semibold())
                .color(theme::ON_ACCENT),
        )
        .fill(theme::ACCENT)
        .stroke(Stroke::NONE)
        .min_size(Vec2::new(0.0, height)),
    )
}

/// Secondary button at the standard 32 px height.
pub fn button(ui: &mut Ui, text: &str) -> Response {
    ui.add(Button::new(text).min_size(Vec2::new(0.0, theme::BUTTON_H)))
}

/// Timecode / number text in JetBrains Mono.
pub fn mono_text(text: impl Into<String>) -> RichText {
    RichText::new(text).font(theme::mono())
}

/// A toggle button with a scissors icon (drawn, the bundled fonts have no
/// scissors glyph) and `text`. Lit while `selected`.
pub fn scissors_toggle(ui: &mut Ui, selected: bool, text: &str) -> Response {
    use egui::{Role, Sense, WidgetInfo, pos2};
    let pad = ui.spacing().button_padding;
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let icon = 14.0;
    let size = Vec2::new(
        pad.x * 2.0 + icon + 4.0 + galley.size().x,
        theme::BUTTON_H.max(galley.size().y + pad.y * 2.0),
    );
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, text));
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&resp, selected);
        ui.painter().rect(
            rect,
            visuals.corner_radius,
            visuals.weak_bg_fill,
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );
        let ink = Stroke::new(1.3, visuals.text_color());
        let o = pos2(rect.min.x + pad.x, rect.center().y - icon / 2.0);
        let p = |x: f32, y: f32| pos2(o.x + x, o.y + y);
        let painter = ui.painter();
        painter.line_segment([p(4.0, 9.0), p(11.0, 0.5)], ink);
        painter.line_segment([p(10.0, 9.0), p(3.0, 0.5)], ink);
        painter.circle_stroke(p(3.2, 11.0), 2.4, ink);
        painter.circle_stroke(p(10.8, 11.0), 2.4, ink);
        let text_pos = pos2(o.x + icon + 4.0, rect.center().y - galley.size().y / 2.0);
        painter.galley(text_pos, galley, visuals.text_color());
    }
    resp
}

/// The nine-point position grid (the thumbnail layout's anchors, also used
/// to place image overlays): `on` is lit; returns the point clicked. Each
/// cell is a button named "`what` top left" and so on.
pub fn anchor_grid(
    ui: &mut Ui,
    id: &str,
    what: &str,
    on: Option<vodsmith_core::thumblayout::Anchor>,
) -> Option<vodsmith_core::thumblayout::Anchor> {
    use vodsmith_core::thumblayout::Anchor;
    let mut picked = None;
    egui::Grid::new(id).spacing([2.0, 2.0]).show(ui, |ui| {
        for (i, a) in Anchor::ALL.into_iter().enumerate() {
            let (r, resp) = ui.allocate_exact_size(egui::vec2(26.0, 22.0), egui::Sense::click());
            let label = format!("{what} {}", anchor_label(a));
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
            let lit = on == Some(a);
            ui.painter()
                .rect_filled(r, 3.0, if lit { theme::ACCENT } else { theme::SURFACE_3 });
            ui.painter().circle_filled(
                r.center(),
                3.0,
                if lit {
                    theme::ON_ACCENT
                } else {
                    theme::TEXT_MUTED
                },
            );
            if resp.clicked() {
                picked = Some(a);
            }
            if i % 3 == 2 {
                ui.end_row();
            }
        }
    });
    picked
}

/// "top left", "centre", ...: an anchor in words.
pub fn anchor_label(a: vodsmith_core::thumblayout::Anchor) -> &'static str {
    use vodsmith_core::thumblayout::Anchor;
    match a {
        Anchor::TopLeft => "top left",
        Anchor::TopCenter => "top centre",
        Anchor::TopRight => "top right",
        Anchor::CenterLeft => "centre left",
        Anchor::Center => "centre",
        Anchor::CenterRight => "centre right",
        Anchor::BottomLeft => "bottom left",
        Anchor::BottomCenter => "bottom centre",
        Anchor::BottomRight => "bottom right",
    }
}
