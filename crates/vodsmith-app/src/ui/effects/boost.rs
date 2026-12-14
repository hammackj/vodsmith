//! Controls of the Boost effect (the game's voice-over): amount, attack,
//! release and hold, "Bake to keyframes", and the track header menu items.

use egui::{Id, Ui};
use vodsmith_core::ducking::{BoostParams, DuckParams};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::EffectParam;
use vodsmith_core::model::{
    AudioRole, Effect, EffectOwner, EffectParams, Project, Track, TrackKind,
};

use super::EffectUi;
use super::duck::{field, from_ms, ms};

pub struct BoostUi;

/// The boost on `track`, if it has one.
pub fn boost_of(project: &Project, track: &Track) -> Option<Effect> {
    project
        .effects_of(EffectOwner::Track(track.id))
        .into_iter()
        .find(|e| matches!(e.params, EffectParams::Boost(_)))
        .cloned()
}

/// The command for a finished edit of the boost's parameters; `None` when
/// nothing changed.
pub fn params_command(effect: &Effect, new: BoostParams) -> Option<EditCommand> {
    let EffectParams::Boost(cur) = effect.params else {
        return None;
    };
    (cur != new).then_some(EditCommand::EditEffect {
        id: effect.id,
        enabled: None,
        params: Some(EffectParams::Boost(new)),
    })
}

/// "Bake to keyframes" for `effect`; `None` if it has no envelope yet.
pub fn bake_command(effect: &Effect) -> Option<EditCommand> {
    effect
        .keys_of(EffectParam::Boost)
        .is_some_and(|k| !k.is_empty())
        .then_some(EditCommand::BakeDuck { id: effect.id })
}

impl EffectUi for BoostUi {
    fn controls(&self, ui: &mut Ui, effect: &Effect) -> Option<EditCommand> {
        let EffectParams::Boost(cur) = effect.params else {
            return None;
        };
        let mut new = cur;
        let base = Id::NULL.with(("effect_boost", effect.id.0));
        ui.horizontal(|ui| {
            ui.label("Amount");
            if let Some(v) = field(
                ui,
                base.with("db"),
                cur.amount_db,
                0.0..=BoostParams::MAX_DB,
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
        let mut over = cur.over_mic;
        if ui
            .checkbox(&mut over, "Also while I talk")
            .on_hover_text(
                "Boost every line of the voice-over, also where the mic talks over it \
                 (pair it with \"Duck under the voice-over\" on the Mic track)",
            )
            .changed()
        {
            new.over_mic = over;
        }
        let mut out = params_command(effect, new);
        let bake = bake_command(effect);
        let resp = ui.add_enabled(bake.is_some(), egui::Button::new("Bake to keyframes"));
        let resp = if bake.is_some() {
            resp.on_hover_text("Turn the envelope into a Gain effect with editable keys")
        } else {
            resp.on_disabled_hover_text(
                "No envelope yet: the game's voice-over has not been transcribed",
            )
        };
        if resp.clicked() {
            out = bake;
        }
        out
    }

    fn summary(&self, effect: &Effect) -> String {
        let EffectParams::Boost(b) = effect.params else {
            return String::new();
        };
        let keys = effect.keys_of(EffectParam::Boost).map_or(0, <[_]>::len);
        let over = if b.over_mic { " over the mic" } else { "" };
        if keys == 0 {
            format!("+{:.0} dB{over}, waiting for the voice-over", b.amount_db)
        } else {
            format!("+{:.0} dB{over}, {keys} keys", b.amount_db)
        }
    }
}

/// The track header menu items: "Boost the voice-over" on a Game track that
/// has no boost yet, and "Bake boost to keyframes" / "Remove the boost" on
/// one that has.
pub fn boost_items(ui: &mut Ui, project: &Project, track: &Track, edits: &mut Vec<EditCommand>) {
    if track.kind != TrackKind::Audio || track.role != Some(AudioRole::Game) {
        return;
    }
    match boost_of(project, track) {
        None => {
            if ui
                .button("Boost the voice-over")
                .on_hover_text(
                    "Raise this track by 6 dB while the game speaks and the mic is quiet \
                     (transcribes the game audio to find it)",
                )
                .clicked()
            {
                edits.push(EditCommand::AddEffect {
                    owner: EffectOwner::Track(track.id),
                    params: EffectParams::Boost(BoostParams::DEFAULT),
                    index: None,
                });
                ui.close();
            }
        }
        Some(boost) => {
            let bake = bake_command(&boost);
            if ui
                .add_enabled(bake.is_some(), egui::Button::new("Bake boost to keyframes"))
                .clicked()
                && let Some(cmd) = bake
            {
                edits.push(cmd);
                ui.close();
            }
            if ui.button("Remove the boost").clicked() {
                edits.push(EditCommand::RemoveEffect { id: boost.id });
                ui.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::*;
    use vodsmith_core::time::Range;

    /// A2 as a Game track with a clip of GAME stream 0, and the voice-over
    /// 10-12 s.
    fn with_boost() -> Project {
        let mut p = project_with_assets();
        p.tracks.iter_mut().find(|t| t.id == A2).unwrap().role = Some(AudioRole::Game);
        insert(&mut p, vec![clip(11, A2, secs(0), secs(30))]);
        let stream = p
            .clip(vodsmith_core::model::ClipId(11))
            .unwrap()
            .stream_index
            .unwrap();
        run(
            &mut p,
            EditCommand::SetVoiceOver {
                asset: GAME,
                stream,
                spans: vec![Range::new(secs(10), secs(12))],
                full: vec![],
            },
        );
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Track(A2),
                params: EffectParams::Boost(BoostParams::DEFAULT),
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
            .build_ui(move |ui| boost_items(ui, &p, &track, &mut q.borrow_mut()));
        h.run();
        for label in ["Boost the voice-over", "Bake boost to keyframes"] {
            if h.query_by_label(label).is_some() {
                h.get_by_label(label).click();
                h.run();
                break;
            }
        }
        queued.take()
    }

    #[test]
    fn the_boost_follows_the_voice_over_and_bakes() {
        let p = with_boost();
        let e = p.effects[0].clone();
        let keys = e.keys_of(EffectParam::Boost).expect("generated keys");
        assert_eq!(keys.len(), 4);
        assert!(keys.iter().any(|k| k.value > 1.9), "{keys:?}");
        assert!(BoostUi.summary(&e).contains("4 keys"));
        // The Game track's menu offers the bake now.
        let game = p.track(A2).unwrap().clone();
        assert!(
            matches!(menu(&p, game).as_slice(), [EditCommand::BakeDuck { .. }]),
            "bake"
        );
        let EffectParams::Boost(b) = e.params else {
            panic!()
        };
        assert!(params_command(&e, b).is_none());
        assert!(
            params_command(
                &e,
                BoostParams {
                    amount_db: 9.0,
                    ..b
                }
            )
            .is_some()
        );
    }

    #[test]
    fn only_a_game_track_offers_the_boost() {
        let mut p = project_with_assets();
        let a1 = p.track(A1).unwrap().clone();
        assert!(menu(&p, a1).is_empty(), "the Mic track");
        p.tracks.iter_mut().find(|t| t.id == A2).unwrap().role = Some(AudioRole::Music);
        let music = p.track(A2).unwrap().clone();
        assert!(menu(&p, music).is_empty(), "a Music track");
        p.tracks.iter_mut().find(|t| t.id == A2).unwrap().role = Some(AudioRole::Game);
        let a2 = p.track(A2).unwrap().clone();
        let cmds = menu(&p, a2);
        assert!(
            matches!(
                cmds.as_slice(),
                [EditCommand::AddEffect {
                    params: EffectParams::Boost(_),
                    ..
                }]
            ),
            "{cmds:?}"
        );
    }
}
