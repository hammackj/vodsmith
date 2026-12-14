//! Controls of the Gain effect: the static gain in dB and a note on keys.

use egui::{DragValue, Id, Ui};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Effect, EffectParam, EffectParams, GainParams};

use super::EffectUi;
use crate::ui::gain::{MAX_DB, MIN_DB, db_to_gain, format_db, gain_to_db, parse_db};

pub struct GainUi;

/// The command for a finished gain edit; `None` when nothing changed.
pub fn gain_command(effect: &Effect, db: f64) -> Option<EditCommand> {
    let gain = db_to_gain(db);
    let cur = effect.params.static_value(EffectParam::Gain)?;
    ((gain - cur).abs() > 1e-9).then_some(EditCommand::EditEffect {
        id: effect.id,
        enabled: None,
        params: Some(EffectParams::Gain(GainParams { gain })),
    })
}

impl EffectUi for GainUi {
    fn controls(&self, ui: &mut Ui, effect: &Effect) -> Option<EditCommand> {
        let cur = effect.params.static_value(EffectParam::Gain)?;
        let keys = effect.keys_of(EffectParam::Gain).map_or(0, <[_]>::len);
        let mut out = None;
        ui.horizontal(|ui| {
            ui.label("Gain");
            // The value being dragged lives in egui's temp memory until the
            // edit ends, so one drag is one command.
            let id = Id::NULL.with(("effect_gain_db", effect.id.0));
            let mut db = ui
                .data(|d| d.get_temp::<f64>(id))
                .unwrap_or_else(|| gain_to_db(cur));
            let resp = ui.add(
                DragValue::new(&mut db)
                    .range(MIN_DB..=MAX_DB)
                    .speed(0.2)
                    .custom_formatter(|v, _| format_db(v))
                    .custom_parser(parse_db)
                    .suffix(" dB"),
            );
            if resp.changed() {
                ui.data_mut(|d| d.insert_temp(id, db));
            }
            if resp.drag_stopped() || resp.lost_focus() {
                ui.data_mut(|d| d.remove::<f64>(id));
                out = gain_command(effect, db);
            }
            if keys > 0 && ui.small_button("Clear keys").clicked() {
                out = Some(EditCommand::SetEffectKeys {
                    id: effect.id,
                    param: EffectParam::Gain,
                    keys: Vec::new(),
                });
            }
        });
        out
    }

    fn summary(&self, effect: &Effect) -> String {
        let keys = effect.keys_of(EffectParam::Gain).map_or(0, <[_]>::len);
        if keys > 0 {
            return format!("{keys} keys");
        }
        let g = effect.params.static_value(EffectParam::Gain).unwrap_or(1.0);
        format!("{} dB", format_db(gain_to_db(g)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::{ClipId, EffectId, EffectOwner};

    fn effect(g: f64) -> Effect {
        Effect {
            id: EffectId(9),
            owner: EffectOwner::Clip(ClipId(1)),
            enabled: true,
            params: EffectParams::Gain(GainParams { gain: g }),
            keys: Vec::new(),
        }
    }

    #[test]
    fn gain_command_only_when_changed() {
        let e = effect(1.0);
        assert!(gain_command(&e, 0.0).is_none());
        assert!(matches!(
            gain_command(&e, -6.0),
            Some(EditCommand::EditEffect {
                params: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn summary_shows_db() {
        assert_eq!(GainUi.summary(&effect(1.0)), "0.0 dB");
    }
}
