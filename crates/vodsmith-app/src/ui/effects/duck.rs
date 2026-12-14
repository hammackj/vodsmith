//! Controls of the Duck effect: amount, attack, release and hold,
//! the "Bake to keyframes" button, and the track header menu items.

use egui::{DragValue, Id, Ui};
use vodsmith_core::ducking::{DuckParams, DuckUnder};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::EffectParam;
use vodsmith_core::model::{
    AudioRole, Effect, EffectOwner, EffectParams, Project, Track, TrackKind,
};
use vodsmith_core::time::Ns;

use super::EffectUi;

pub struct DuckUi;

/// The duck on `track`, if it has one.
pub fn duck_of(project: &Project, track: &Track) -> Option<Effect> {
    project
        .effects_of(EffectOwner::Track(track.id))
        .into_iter()
        .find(|e| matches!(e.params, EffectParams::Duck(_)))
        .cloned()
}

/// The command for a finished edit of the duck's parameters; `None` when
/// nothing changed.
pub fn params_command(effect: &Effect, new: DuckParams) -> Option<EditCommand> {
    let EffectParams::Duck(cur) = effect.params else {
        return None;
    };
    (cur != new).then_some(EditCommand::EditEffect {
        id: effect.id,
        enabled: None,
        params: Some(EffectParams::Duck(new)),
    })
}

/// "Bake to keyframes" for `effect`; `None` if it has no envelope yet.
pub fn bake_command(effect: &Effect) -> Option<EditCommand> {
    effect
        .keys_of(EffectParam::Duck)
        .is_some_and(|k| !k.is_empty())
        .then_some(EditCommand::BakeDuck { id: effect.id })
}

/// One drag value whose edit finishes when the drag or the typing ends, so a
/// drag is one command. Returns the final value then.
pub(super) fn field(
    ui: &mut Ui,
    id: Id,
    cur: f64,
    range: std::ops::RangeInclusive<f64>,
    suffix: &str,
) -> Option<f64> {
    let mut v = ui.data(|d| d.get_temp::<f64>(id)).unwrap_or(cur);
    let resp = ui.add(
        DragValue::new(&mut v)
            .range(range)
            .speed(1.0)
            .suffix(suffix),
    );
    if resp.changed() {
        ui.data_mut(|d| d.insert_temp(id, v));
    }
    if resp.drag_stopped() || resp.lost_focus() {
        ui.data_mut(|d| d.remove::<f64>(id));
        return Some(v);
    }
    None
}

pub(super) fn ms(n: Ns) -> f64 {
    n.0 as f64 / 1e6
}

pub(super) fn from_ms(v: f64) -> Ns {
    Ns((v * 1e6).round() as i64)
}

impl EffectUi for DuckUi {
    fn controls(&self, ui: &mut Ui, effect: &Effect) -> Option<EditCommand> {
        let EffectParams::Duck(cur) = effect.params else {
            return None;
        };
        let mut new = cur;
        let base = Id::NULL.with(("effect_duck", effect.id.0));
        ui.horizontal(|ui| {
            ui.label("Amount");
            if let Some(v) = field(
                ui,
                base.with("db"),
                cur.amount_db,
                DuckParams::MIN_DB..=0.0,
                " dB",
            ) {
                new.amount_db = v;
            }
            ui.label("Attack");
            if let Some(v) = field(
                ui,
                base.with("attack"),
                ms(cur.attack),
                ms(DuckParams::MIN_RAMP)..=ms(DuckParams::MAX_TIME),
                " ms",
            ) {
                new.attack = from_ms(v);
            }
        });
        ui.horizontal(|ui| {
            ui.label("Hold");
            if let Some(v) = field(
                ui,
                base.with("hold"),
                ms(cur.hold),
                0.0..=ms(DuckParams::MAX_TIME),
                " ms",
            ) {
                new.hold = from_ms(v);
            }
            ui.label("Release");
            if let Some(v) = field(
                ui,
                base.with("release"),
                ms(cur.release),
                ms(DuckParams::MIN_RAMP)..=ms(DuckParams::MAX_TIME),
                " ms",
            ) {
                new.release = from_ms(v);
            }
        });
        let mut out = params_command(effect, new);
        let bake = bake_command(effect);
        let resp = ui.add_enabled(bake.is_some(), egui::Button::new("Bake to keyframes"));
        let resp = if bake.is_some() {
            resp.on_hover_text("Turn the envelope into a Gain effect with editable keys")
        } else {
            resp.on_disabled_hover_text("No envelope yet: the mic's speech has not been analyzed")
        };
        if resp.clicked() {
            out = bake;
        }
        out
    }

    fn summary(&self, effect: &Effect) -> String {
        let EffectParams::Duck(d) = effect.params else {
            return String::new();
        };
        let keys = effect.keys_of(EffectParam::Duck).map_or(0, <[_]>::len);
        let (under, waiting) = match d.under {
            DuckUnder::Mic => ("", "the mic's speech"),
            DuckUnder::VoiceOver => (" under the voice-over", "the voice-over"),
        };
        if keys == 0 {
            format!("{:.0} dB{under}, waiting for {waiting}", d.amount_db)
        } else {
            format!("{:.0} dB{under}, {keys} keys", d.amount_db)
        }
    }
}

/// The track header menu items: "Duck under the mic" on a track
/// that has no duck yet (on the Mic track itself "Duck under the
/// voice-over"), and "Bake ducking to keyframes" / "Remove ducking" on one
/// that has.
pub fn duck_items(ui: &mut Ui, project: &Project, track: &Track, edits: &mut Vec<EditCommand>) {
    if track.kind != TrackKind::Audio {
        return;
    }
    let (label, hover, params) = if track.role == Some(AudioRole::Mic) {
        (
            "Duck under the voice-over",
            "Lower the mic by 12 dB while the game's voice-over plays, also where you \
             talk over it (transcribes the game audio to find it)",
            DuckParams::UNDER_VOICE_OVER,
        )
    } else {
        (
            "Duck under the mic",
            "Lower this track by 12 dB while the mic is speaking",
            DuckParams::DEFAULT,
        )
    };
    match duck_of(project, track) {
        None => {
            if ui.button(label).on_hover_text(hover).clicked() {
                edits.push(EditCommand::AddEffect {
                    owner: EffectOwner::Track(track.id),
                    params: EffectParams::Duck(params),
                    index: None,
                });
                ui.close();
            }
        }
        Some(duck) => {
            let bake = bake_command(&duck);
            if ui
                .add_enabled(
                    bake.is_some(),
                    egui::Button::new("Bake ducking to keyframes"),
                )
                .clicked()
                && let Some(cmd) = bake
            {
                edits.push(cmd);
                ui.close();
            }
            if ui.button("Remove ducking").clicked() {
                edits.push(EditCommand::RemoveEffect { id: duck.id });
                ui.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::ducking::SpeechSpans;
    use vodsmith_core::model::TrackId;
    use vodsmith_core::testutil::*;
    use vodsmith_core::time::Range;

    fn music(p: &Project) -> Track {
        p.track(A2).unwrap().clone()
    }

    fn with_duck() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, A1, secs(0), secs(30)),
                clip(11, A2, secs(0), secs(30)),
            ],
        );
        run(
            &mut p,
            EditCommand::SetSpeech {
                asset: GAME,
                stream: 0,
                spans: vec![Range::new(secs(10), secs(12))],
            },
        );
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Track(A2),
                params: EffectParams::Duck(DuckParams::DEFAULT),
                index: None,
            },
        );
        p
    }

    fn menu(p: &Project, track: Track) -> Vec<EditCommand> {
        use egui_kittest::Harness;
        use egui_kittest::kittest::Queryable;
        let queued = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let (q, p) = (queued.clone(), p.clone());
        let mut h = Harness::builder()
            .with_accessibility_check(false)
            .build_ui(move |ui| duck_items(ui, &p, &track, &mut q.borrow_mut()));
        h.run();
        for label in [
            "Duck under the mic",
            "Duck under the voice-over",
            "Bake ducking to keyframes",
        ] {
            if h.query_by_label(label).is_some() {
                h.get_by_label(label).click();
                h.run();
                break;
            }
        }
        queued.take()
    }

    #[test]
    fn the_menu_adds_a_default_duck_on_music() {
        let p = project_with_assets();
        let cmds = menu(&p, music(&p));
        let [
            EditCommand::AddEffect {
                owner: EffectOwner::Track(t),
                params: EffectParams::Duck(d),
                ..
            },
        ] = cmds.as_slice()
        else {
            panic!("{cmds:?}");
        };
        assert_eq!(*t, A2);
        assert_eq!(d.amount_db, -12.0);
    }

    #[test]
    fn the_menu_bakes_an_existing_duck() {
        let p = with_duck();
        let cmds = menu(&p, music(&p));
        assert!(
            matches!(cmds.as_slice(), [EditCommand::BakeDuck { .. }]),
            "{cmds:?}"
        );
    }

    #[test]
    fn the_mic_track_ducks_under_the_voice_over() {
        let p = project_with_assets();
        let mic = p.track(A1).unwrap().clone();
        let cmds = menu(&p, mic);
        assert!(
            matches!(
                cmds.as_slice(),
                [EditCommand::AddEffect {
                    owner: EffectOwner::Track(A1),
                    params: EffectParams::Duck(DuckParams {
                        under: DuckUnder::VoiceOver,
                        ..
                    }),
                    ..
                }]
            ),
            "{cmds:?}"
        );
        let _ = TrackId(1);
    }

    #[test]
    fn bake_needs_keys_and_edits_only_when_changed() {
        let p = with_duck();
        let e = p.effects[0].clone();
        assert!(bake_command(&e).is_some());
        let mut none = e.clone();
        none.keys.clear();
        assert!(bake_command(&none).is_none());
        let EffectParams::Duck(d) = e.params else {
            panic!()
        };
        assert!(params_command(&e, d).is_none());
        assert!(
            params_command(
                &e,
                DuckParams {
                    amount_db: -20.0,
                    ..d
                }
            )
            .is_some()
        );
        assert!(DuckUi.summary(&e).contains("keys"));
        let _ = SpeechSpans {
            asset: GAME,
            stream: 0,
            spans: vec![],
            full: vec![],
        };
    }
}
