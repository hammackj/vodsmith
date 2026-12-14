//! Controls of the Voice cleanup effect: noise
//! suppression level, gate, compressor and EQ preset, and the one-click
//! "Clean up voice" action of the Mic track header.

use egui::Ui;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{CompressorPreset, EqPreset, NoiseLevel, VoiceCleanupParams};
use vodsmith_core::model::{
    AudioRole, Effect, EffectOwner, EffectParams, Project, Track, TrackKind,
};

use super::EffectUi;

pub struct VoiceCleanupUi;

fn params_of(effect: &Effect) -> Option<VoiceCleanupParams> {
    match effect.params {
        EffectParams::VoiceCleanup(v) => Some(v),
        _ => None,
    }
}

/// The command that sets `v` on `effect`; `None` when nothing changed.
pub fn edit_command(effect: &Effect, v: VoiceCleanupParams) -> Option<EditCommand> {
    (params_of(effect)? != v).then_some(EditCommand::EditEffect {
        id: effect.id,
        enabled: None,
        params: Some(EffectParams::VoiceCleanup(v)),
    })
}

fn combo<T: Copy + PartialEq>(
    ui: &mut Ui,
    id: (&str, u64),
    label: &str,
    current: T,
    options: &[T],
    text: impl Fn(T) -> &'static str,
) -> Option<T> {
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.label(label);
        egui::ComboBox::from_id_salt(id)
            .selected_text(text(current))
            .show_ui(ui, |ui| {
                for o in options {
                    if ui.selectable_label(*o == current, text(*o)).clicked() {
                        picked = Some(*o);
                    }
                }
            });
    });
    picked
}

impl EffectUi for VoiceCleanupUi {
    fn controls(&self, ui: &mut Ui, effect: &Effect) -> Option<EditCommand> {
        let cur = params_of(effect)?;
        let mut next = cur;
        let key = effect.id.0;
        if let Some(n) = combo(
            ui,
            ("vc_noise", key),
            "Noise",
            cur.noise,
            &NoiseLevel::ALL,
            NoiseLevel::label,
        ) {
            next.noise = n;
        }
        ui.horizontal(|ui| {
            ui.label("Gate");
            ui.checkbox(&mut next.gate, "Quiet parts down");
        });
        if let Some(c) = combo(
            ui,
            ("vc_comp", key),
            "Compressor",
            cur.compressor,
            &CompressorPreset::ALL,
            CompressorPreset::label,
        ) {
            next.compressor = c;
        }
        if let Some(e) = combo(
            ui,
            ("vc_eq", key),
            "EQ",
            cur.eq,
            &EqPreset::ALL,
            EqPreset::label,
        ) {
            next.eq = e;
        }
        edit_command(effect, next)
    }

    fn summary(&self, effect: &Effect) -> String {
        let Some(v) = params_of(effect) else {
            return String::new();
        };
        if v.is_neutral() {
            return "off".to_string();
        }
        let mut parts = Vec::new();
        if v.noise != NoiseLevel::Off {
            parts.push(format!("noise {}", v.noise.label().to_lowercase()));
        }
        if v.gate {
            parts.push("gate".to_string());
        }
        if v.compressor != CompressorPreset::Off {
            parts.push(format!("comp {}", v.compressor.label().to_lowercase()));
        }
        if v.eq != EqPreset::Flat {
            parts.push(v.eq.label().to_lowercase());
        }
        parts.join(", ")
    }
}

/// True for the track "Clean up voice" is offered on: an audio track with
/// the Mic role.
pub fn is_mic_track(track: &Track) -> bool {
    track.kind == TrackKind::Audio && track.role == Some(AudioRole::Mic)
}

/// The "Clean up voice" command for `track`: adds the default chain as a
/// track effect, one undo step. `Err` with the reason when it cannot be
/// applied (not a mic track, or the track already has a voice cleanup).
pub fn clean_up_voice_command(project: &Project, track: &Track) -> Result<EditCommand, String> {
    if !is_mic_track(track) {
        return Err("Only a Mic track can be cleaned up".to_string());
    }
    let already = project
        .effects_of(EffectOwner::Track(track.id))
        .iter()
        .any(|e| matches!(e.params, EffectParams::VoiceCleanup(_)));
    if already {
        return Err("This track already has Voice cleanup".to_string());
    }
    Ok(EditCommand::AddEffect {
        owner: EffectOwner::Track(track.id),
        params: EffectParams::VoiceCleanup(VoiceCleanupParams::CLEAN_UP),
        index: None,
    })
}

/// The menu item on the Mic track header; a click queues the command.
pub fn clean_up_voice_item(
    ui: &mut Ui,
    project: &Project,
    track: &Track,
    edits: &mut Vec<EditCommand>,
) {
    if !is_mic_track(track) {
        return;
    }
    let cmd = clean_up_voice_command(project, track);
    let resp = ui.add_enabled(cmd.is_ok(), egui::Button::new("Clean up voice"));
    let resp = match &cmd {
        Err(e) => resp.on_disabled_hover_text(e.clone()),
        Ok(_) => resp.on_hover_text("Noise suppression, light compression and voice EQ"),
    };
    if resp.clicked()
        && let Ok(cmd) = cmd
    {
        edits.push(cmd);
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::*;

    fn mic(p: &Project) -> Track {
        p.tracks
            .iter()
            .find(|t| t.role == Some(AudioRole::Mic))
            .unwrap()
            .clone()
    }

    #[test]
    fn clean_up_adds_the_default_chain_in_one_undo_step() {
        let mut p = project_with_assets();
        let t = mic(&p);
        let cmd = clean_up_voice_command(&p, &t).unwrap();
        // Apply and undo round-trip: one command, one undo step.
        let after = assert_round_trip(&p, cmd.clone());
        run(&mut p, cmd);
        assert_eq!(p.effects, after.effects);
        assert_eq!(p.effects.len(), 1);
        assert_eq!(p.effects[0].owner, EffectOwner::Track(t.id));
        assert_eq!(
            p.effects[0].params,
            EffectParams::VoiceCleanup(VoiceCleanupParams::CLEAN_UP)
        );
        // A second click is refused: it would stack two chains.
        assert!(clean_up_voice_command(&p, &t).is_err());
    }

    #[test]
    fn only_mic_tracks_offer_it() {
        let p = project_with_assets();
        let game = p
            .tracks
            .iter()
            .find(|t| t.kind == TrackKind::Audio && t.role != Some(AudioRole::Mic))
            .unwrap();
        assert!(clean_up_voice_command(&p, game).is_err());
        let video = p
            .tracks
            .iter()
            .find(|t| t.kind == TrackKind::Video)
            .unwrap();
        assert!(!is_mic_track(video));
    }

    #[test]
    fn edits_only_when_something_changed() {
        let mut p = project_with_assets();
        let t = mic(&p);
        let cmd = clean_up_voice_command(&p, &t).unwrap();
        run(&mut p, cmd);
        let e = &p.effects[0];
        assert!(edit_command(e, VoiceCleanupParams::CLEAN_UP).is_none());
        let more = VoiceCleanupParams {
            noise: NoiseLevel::High,
            ..VoiceCleanupParams::CLEAN_UP
        };
        assert_eq!(
            edit_command(e, more),
            Some(EditCommand::EditEffect {
                id: e.id,
                enabled: None,
                params: Some(EffectParams::VoiceCleanup(more)),
            })
        );
        assert_eq!(
            VoiceCleanupUi.summary(e),
            "noise moderate, comp gentle, voice clarity"
        );
    }

    #[test]
    fn the_menu_item_queues_the_command_when_clicked() {
        use egui_kittest::Harness;
        use egui_kittest::kittest::Queryable;
        use std::cell::RefCell;
        use std::rc::Rc;
        let p = project_with_assets();
        let t = mic(&p);
        let queued: Rc<RefCell<Vec<EditCommand>>> = Rc::default();
        let q = queued.clone();
        let mut h = Harness::builder()
            .with_accessibility_check(false)
            .build_ui(move |ui| {
                clean_up_voice_item(ui, &p, &t, &mut q.borrow_mut());
            });
        h.run();
        h.get_by_label("Clean up voice").click();
        h.run();
        assert!(matches!(
            queued.borrow().as_slice(),
            [EditCommand::AddEffect {
                params: EffectParams::VoiceCleanup(_),
                ..
            }]
        ));
    }
}
