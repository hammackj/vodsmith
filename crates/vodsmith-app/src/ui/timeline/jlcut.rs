//! The J/L cut marker: on a linked audio clip that starts before or
//! ends after its video, the part outside the group is tinted and a line with
//! a `J` or `L` sits at the cut. The shape and the letter are enough without
//! the colour.

use egui::{Align2, FontId, Painter, Pos2, Rect, Stroke, pos2};

use vodsmith_core::model::Clip;

use super::geometry::TimelineView;
use crate::ui::theme;

/// Smallest width (px) of an early or late part that is worth a letter.
const MIN_LETTER_W: f32 = 14.0;

pub fn draw(painter: &Painter, view: &TimelineView, clip: &Clip, rect: Rect, origin: Pos2) {
    let tint = theme::ACCENT.gamma_multiply(0.28);
    let line = Stroke::new(1.5, theme::ACCENT);
    if clip.jl.lead > vodsmith_core::time::Ns::ZERO {
        let x = (origin.x + view.x_for(clip.core_start())).clamp(rect.min.x, rect.max.x);
        let part = Rect::from_min_max(rect.min, pos2(x, rect.max.y));
        painter.rect_filled(part, 0, tint);
        painter.vline(x, rect.y_range(), line);
        if part.width() >= MIN_LETTER_W {
            painter.text(
                pos2(x - 4.0, rect.max.y - 3.0),
                Align2::RIGHT_BOTTOM,
                "J",
                FontId::proportional(theme::LABEL_PX),
                theme::TEXT,
            );
        }
    }
    if clip.jl.tail > vodsmith_core::time::Ns::ZERO {
        let x = (origin.x + view.x_for(clip.core_end())).clamp(rect.min.x, rect.max.x);
        let part = Rect::from_min_max(pos2(x, rect.min.y), rect.max);
        painter.rect_filled(part, 0, tint);
        painter.vline(x, rect.y_range(), line);
        if part.width() >= MIN_LETTER_W {
            painter.text(
                pos2(x + 4.0, rect.max.y - 3.0),
                Align2::LEFT_BOTTOM,
                "L",
                FontId::proportional(theme::LABEL_PX),
                theme::TEXT,
            );
        }
    }
}
