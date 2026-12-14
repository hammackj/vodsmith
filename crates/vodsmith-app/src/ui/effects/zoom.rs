//! Controls of the Zoom effect: a constant zoom has scale and
//! centre fields; one with punch-ins (keyed scale) is edited on the
//! preview and with the Punch in button, so the row only says how many.

use egui::{DragValue, Id, Ui};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::EffectParam;
use vodsmith_core::model::{Effect, EffectParams};
use vodsmith_core::zoom::ZOOM_MAX;

use super::EffectUi;

pub struct ZoomUi;

/// Number of punch-ins: scale keys come in fours (1, S, S, 1).
fn punch_ins(effect: &Effect) -> usize {
    effect
        .keys_of(EffectParam::ZoomScale)
        .map_or(0, |k| k.len().div_ceil(4))
}

fn drag(
    ui: &mut Ui,
    key: (&'static str, u64),
    cur: f64,
    range: std::ops::RangeInclusive<f64>,
    speed: f64,
) -> Option<f64> {
    let id = Id::NULL.with(key);
    let mut v = ui.data(|d| d.get_temp::<f64>(id)).unwrap_or(cur);
    let resp = ui.add(DragValue::new(&mut v).range(range).speed(speed));
    if resp.changed() {
        ui.data_mut(|d| d.insert_temp(id, v));
    }
    if resp.drag_stopped() || resp.lost_focus() {
        ui.data_mut(|d| d.remove::<f64>(id));
        return ((v - cur).abs() > 1e-9).then_some(v);
    }
    None
}

impl EffectUi for ZoomUi {
    fn controls(&self, ui: &mut Ui, effect: &Effect) -> Option<EditCommand> {
        let EffectParams::Zoom(z) = effect.params else {
            return None;
        };
        let n = punch_ins(effect);
        if n > 0 {
            ui.label(format!(
                "{n} punch-in{}. Drag the preview to move the centre.",
                if n == 1 { "" } else { "s" }
            ));
            return None;
        }
        let id = effect.id.0;
        let mut next = z;
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label("Scale");
            if let Some(v) = drag(ui, ("zoom_scale", id), z.scale, 1.0..=ZOOM_MAX, 0.01) {
                next.scale = v;
                changed = true;
            }
            ui.label("Centre");
            if let Some(v) = drag(ui, ("zoom_cx", id), z.cx, 0.0..=1.0, 0.005) {
                next.cx = v;
                changed = true;
            }
            if let Some(v) = drag(ui, ("zoom_cy", id), z.cy, 0.0..=1.0, 0.005) {
                next.cy = v;
                changed = true;
            }
        });
        (changed && next != z).then_some(EditCommand::EditEffect {
            id: effect.id,
            enabled: None,
            params: Some(EffectParams::Zoom(next)),
        })
    }

    fn summary(&self, effect: &Effect) -> String {
        match punch_ins(effect) {
            0 => match effect.params {
                EffectParams::Zoom(z) => format!("{:.2}x", z.scale),
                _ => String::new(),
            },
            1 => "1 punch-in".into(),
            n => format!("{n} punch-ins"),
        }
    }
}
