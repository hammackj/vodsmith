//! Clip speed: the "Speed" submenu of the clip menu, the speed
//! badge text, and the "Speed up" choice shared with the cuts panel.
//!
//! With clips picked the menu sets their speed; with only a timeline range
//! selected it speeds the range up instead (splitting at its edges).

use egui::{TextEdit, Ui};
use vodsmith_core::edit::{EditCommand, plan_speed_up};
use vodsmith_core::model::{Clip, ClipId, Project, SpeedAudio};
use vodsmith_core::time::{Range, Speed};

/// The speeds offered directly in the menu.
pub const PRESETS: [(i64, &str); 3] = [(2, "2\u{d7}"), (4, "4\u{d7}"), (8, "8\u{d7}")];

/// The text on a clip's speed badge, `None` at normal speed.
pub fn badge_text(c: &Clip) -> Option<String> {
    if c.speed.is_normal() {
        return None;
    }
    let mut s = c.speed.label().replace('x', "\u{d7}");
    if c.speed_audio.muted_at(c.speed) {
        s.push_str(" \u{b7} muted");
    }
    Some(s)
}

fn command(
    project: &Project,
    clips: &[ClipId],
    range: Option<Range>,
    speed: Speed,
    audio: SpeedAudio,
) -> Option<EditCommand> {
    if clips.is_empty() {
        let r = range?;
        if speed.is_normal() {
            return None;
        }
        return plan_speed_up(project, &[r], speed, audio).ok();
    }
    Some(EditCommand::SetClipSpeed {
        clips: clips.to_vec(),
        speed,
        audio,
    })
}

/// The "Speed" submenu. `clips` are the picked non-title clips (may be empty
/// when `range` is the target).
pub fn speed_submenu(
    ui: &mut Ui,
    project: &Project,
    clips: &[ClipId],
    range: Option<Range>,
    edits: &mut Vec<EditCommand>,
) {
    if clips.is_empty() && range.is_none() {
        return;
    }
    let label = if clips.is_empty() {
        "Speed up"
    } else {
        "Speed"
    };
    ui.menu_button(label, |ui| {
        let keep_id = ui.scope_id().with("speed_keep");
        let mut keep = ui.data(|d| d.get_temp::<bool>(keep_id)).unwrap_or(false);
        let audio = if keep {
            SpeedAudio::Keep
        } else {
            SpeedAudio::Auto
        };
        for (n, text) in PRESETS {
            if ui.button(text).clicked()
                && let Some(sp) = Speed::new(n, 1)
                && let Some(c) = command(project, clips, range, sp, audio)
            {
                edits.push(c);
                ui.close();
            }
        }
        ui.menu_button("Custom\u{2026}", |ui| {
            let id = ui.scope_id().with("speed_custom");
            let mut text = ui
                .data(|d| d.get_temp::<String>(id))
                .unwrap_or_else(|| "1.5x".into());
            ui.add(TextEdit::singleline(&mut text).desired_width(80.0));
            let parsed = Speed::parse(&text).ok();
            let apply = ui.add_enabled(parsed.is_some(), egui::Button::new("Apply"));
            if apply.clicked()
                && let Some(c) = parsed.and_then(|s| command(project, clips, range, s, audio))
            {
                edits.push(c);
                ui.close();
            }
            ui.data_mut(|d| d.insert_temp(id, text));
        });
        if !clips.is_empty() && ui.button("Normal speed").clicked() {
            edits.push(EditCommand::SetClipSpeed {
                clips: clips.to_vec(),
                speed: Speed::NORMAL,
                audio: SpeedAudio::Auto,
            });
            ui.close();
        }
        ui.separator();
        if ui
            .checkbox(&mut keep, "Keep audio (pitch-corrected)")
            .changed()
        {
            ui.data_mut(|d| d.insert_temp(keep_id, keep));
        }
    });
}
