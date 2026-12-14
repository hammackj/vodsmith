//! Track header controls: M and S toggles, a gain drag value in dB
//! (stored linear) and a context menu to rename, add and remove tracks.
//! Every change is queued as an `EditCommand` on the timeline state; volume
//! drags queue theirs on release only.

use egui::{Button, DragValue, Id, Rect, Sense, Ui, pos2, vec2};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::gain::GainTarget;
use vodsmith_core::model::{Project, Track, TrackId, TrackKind};

use super::{Rename, RenameTarget, TimelineState};
use crate::ui::gain::{MAX_DB, MIN_DB, db_to_gain, format_db, gain_to_db, parse_db};
use crate::ui::theme;

const BTN_W: f32 = 20.0;
const ROW_H: f32 = 17.0;

/// A free name for a new track: `V2`, `A3`, `O1`, ...
pub fn next_track_name(project: &Project, kind: TrackKind) -> String {
    let prefix = match kind {
        TrackKind::Video => "V",
        TrackKind::Audio => "A",
        TrackKind::Overlay => "O",
    };
    let mut n = project.tracks.iter().filter(|t| t.kind == kind).count() + 1;
    loop {
        let name = format!("{prefix}{n}");
        if !project.tracks.iter().any(|t| t.name == name) {
            return name;
        }
        n += 1;
    }
}

/// The header rectangle of a track lane (screen coordinates).
fn header_rect(state: &TimelineState, canvas: Rect, track: TrackId) -> Option<Rect> {
    let lane = state.view.lane_for_track(track)?;
    Some(Rect::from_min_max(
        canvas.min + vec2(0.0, lane.top + 1.0),
        canvas.min + vec2(state.view.header_w - 4.0, lane.bottom() - 1.0),
    ))
}

/// Interactive parts of every visible track header. Painting of the header
/// background and names is in `paint`.
pub fn show(ui: &mut Ui, state: &mut TimelineState, project: &Project, canvas: Rect) {
    // Headers scrolled under the ruler or past the bottom are neither drawn
    // nor clickable.
    let visible = Rect::from_min_max(
        pos2(canvas.min.x, canvas.min.y + state.view.fixed_h()),
        canvas.max,
    );
    ui.scope(|ui| {
        ui.set_clip_rect(ui.clip_rect().intersect(visible));
        show_headers(ui, state, project, canvas);
    });
    rename_ui(ui, state, project, canvas);
}

fn show_headers(ui: &mut Ui, state: &mut TimelineState, project: &Project, canvas: Rect) {
    for (index, track) in project.tracks.iter().enumerate() {
        let Some(r) = header_rect(state, canvas, track.id) else {
            continue;
        };
        if !ui.is_rect_visible(r) {
            continue;
        }
        let resp = ui.interact(r, Id::NULL.with(("tl_header", track.id)), Sense::click());
        resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Label, true, format!("Track {}", track.name))
        });
        if resp.double_clicked() {
            start_rename(state, track);
        }
        resp.context_menu(|ui| track_menu(ui, state, project, track, index));
        let tall_enough = state
            .view
            .lane_for_track(track.id)
            .is_some_and(|l| super::geometry::show_mix_row(l.height));
        if track.kind == TrackKind::Audio && tall_enough {
            mix_controls(ui, state, track, r);
        }
    }
}

fn start_rename(state: &mut TimelineState, track: &Track) {
    state.rename = Some(Rename {
        target: RenameTarget::Track(track.id),
        text: track.name.clone(),
        fresh: true,
    });
}

fn track_menu(
    ui: &mut Ui,
    state: &mut TimelineState,
    project: &Project,
    track: &Track,
    index: usize,
) {
    if ui.button("Rename...").clicked() {
        start_rename(state, track);
        ui.close();
    }
    let on_track: std::collections::BTreeSet<_> = project
        .clips
        .iter()
        .filter(|c| c.track == track.id)
        .map(|c| c.id)
        .collect();
    if ui
        .add_enabled(
            !on_track.is_empty(),
            Button::new("Select all clips on this track"),
        )
        .clicked()
    {
        state.selection.clear();
        state.selection.clips = on_track;
        ui.close();
    }
    if ui
        .button(format!("Add {} track below", kind_word(track.kind)))
        .clicked()
    {
        state.edits.push(EditCommand::AddTrack {
            kind: track.kind,
            name: next_track_name(project, track.kind),
            role: None,
            index: Some(index + 1),
        });
        ui.close();
    }
    let used = project.clips.iter().any(|c| c.track == track.id);
    let remove = ui
        .add_enabled(!used, Button::new("Remove track"))
        .on_disabled_hover_text("Only an empty track can be removed");
    if remove.clicked() {
        state.edits.push(EditCommand::RemoveTrack { id: track.id });
        ui.close();
    }
    if track.kind == TrackKind::Audio {
        crate::ui::gain_presets::preset_submenu(
            ui,
            project,
            GainTarget::Track(track.id),
            &mut state.edits,
        );
        crate::ui::effects::voice::clean_up_voice_item(ui, project, track, &mut state.edits);
        crate::ui::effects::duck::duck_items(ui, project, track, &mut state.edits);
        crate::ui::effects::boost::boost_items(ui, project, track, &mut state.edits);
    }
    crate::ui::effects::colour::track_menu(ui, project, track, &mut state.edits);
    ui.separator();
    if ui.button("Reset all track heights").clicked() {
        state.view.reset_all_heights();
        state.ui_dirty = true;
        ui.close();
    }
}

fn kind_word(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Video => "video",
        TrackKind::Audio => "audio",
        TrackKind::Overlay => "overlay",
    }
}

fn mix_controls(ui: &mut Ui, state: &mut TimelineState, track: &Track, header: Rect) {
    let row = Rect::from_min_size(
        pos2(header.min.x + 4.0, header.max.y - ROW_H - 2.0),
        vec2(header.width() - 8.0, ROW_H),
    );
    // Painted by hand: egui buttons have a minimum height larger than this row.
    let toggle = |ui: &mut Ui, x: f32, text: &str, on: bool, tip: &str| {
        let rect = Rect::from_min_size(pos2(x, row.min.y), vec2(BTN_W, ROW_H));
        let resp = ui
            .interact(
                rect,
                Id::NULL.with(("tl_toggle", track.id, text)),
                Sense::click(),
            )
            .on_hover_text(tip);
        resp.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::CheckBox,
                true,
                on,
                format!("{tip} {}", track.name),
            )
        });
        let (fill, fg) = match (on, resp.hovered()) {
            (true, _) => (theme::ACCENT, theme::ON_ACCENT),
            (false, true) => (theme::SURFACE_3, theme::TEXT),
            (false, false) => (theme::BG, theme::TEXT),
        };
        let p = ui.painter();
        p.rect(
            rect,
            theme::R_SMALL,
            fill,
            egui::Stroke::new(1.0, if on { theme::ACCENT } else { theme::BORDER }),
            egui::StrokeKind::Inside,
        );
        p.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(theme::LABEL_PX),
            fg,
        );
        resp.clicked()
    };
    if toggle(ui, row.min.x, "M", track.muted, "Mute") {
        state.edits.push(EditCommand::SetTrackMix {
            id: track.id,
            muted: Some(!track.muted),
            solo: None,
            gain: None,
        });
    }
    if toggle(ui, row.min.x + BTN_W + 2.0, "S", track.solo, "Solo") {
        state.edits.push(EditCommand::SetTrackMix {
            id: track.id,
            muted: None,
            solo: Some(!track.solo),
            gain: None,
        });
    }

    let gx = row.min.x + 2.0 * (BTN_W + 2.0);
    let grect = Rect::from_min_max(pos2(gx, row.min.y), row.max);
    let mut db = match state.gain_edit {
        Some((id, db)) if id == track.id => db,
        _ => gain_to_db(track.gain),
    };
    let resp = ui
        .scope_builder(egui::UiBuilder::new().max_rect(grect), |ui| {
            let sp = ui.spacing_mut();
            sp.interact_size = vec2(0.0, ROW_H);
            sp.button_padding = vec2(4.0, 0.0);
            ui.add_sized(
                grect.size(),
                DragValue::new(&mut db)
                    .range(MIN_DB..=MAX_DB)
                    .speed(0.2)
                    .custom_formatter(|v, _| format_db(v))
                    .custom_parser(parse_db)
                    .suffix(" dB"),
            )
        })
        .inner
        .on_hover_text("Track volume (drag, or click to type)");
    resp.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(
            egui::Role::SpinButton,
            true,
            format!("Volume {}", track.name),
        );
        info.value = Some(db);
        info
    });
    if resp.changed() {
        state.gain_edit = Some((track.id, db));
    }
    // A change that is not part of a drag or of typing (a screen reader's
    // SetValue, say) has no later "stopped" event: commit it right away.
    let settled = resp.changed() && !resp.dragged() && !resp.has_focus();
    if (settled || resp.drag_stopped() || resp.lost_focus())
        && let Some((id, db)) = state.gain_edit.take_if(|(id, _)| *id == track.id)
    {
        let gain = db_to_gain(db);
        if (gain - track.gain).abs() > 1e-9 {
            state.edits.push(EditCommand::SetTrackMix {
                id,
                muted: None,
                solo: None,
                gain: Some(gain),
            });
        }
    }
}

/// The inline text field for renaming a marker or a track.
fn rename_ui(ui: &mut Ui, state: &mut TimelineState, project: &Project, canvas: Rect) {
    let Some(r) = state.rename.as_mut() else {
        return;
    };
    let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let rect = match r.target {
        RenameTarget::Track(id) => {
            let Some(hr) = header_rect(state, canvas, id) else {
                state.rename = None;
                return;
            };
            Rect::from_min_size(hr.min + vec2(2.0, 1.0), vec2(hr.width() - 4.0, 18.0))
        }
        RenameTarget::Marker(id) => {
            let Some(m) = project.markers.iter().find(|m| m.id == id) else {
                state.rename = None;
                return;
            };
            let ruler_bottom = state.view.lanes.first().map_or(0.0, |l| l.bottom());
            let x = canvas.min.x + state.view.x_for(m.at);
            Rect::from_min_size(
                pos2(x - 8.0, canvas.min.y + ruler_bottom - 22.0),
                vec2(140.0, 18.0),
            )
        }
    };
    let Some(r) = state.rename.as_mut() else {
        return;
    };
    if escape {
        state.rename = None;
        return;
    }
    let resp = ui.put(rect, egui::TextEdit::singleline(&mut r.text));
    if r.fresh {
        resp.request_focus();
        r.fresh = false;
    }
    if resp.lost_focus() {
        let text = r.text.trim().to_string();
        let target = r.target;
        state.rename = None;
        if text.is_empty() {
            return;
        }
        let cmd = match target {
            RenameTarget::Track(id) => project
                .track(id)
                .is_some_and(|t| t.name != text)
                .then_some(EditCommand::RenameTrack { id, name: text }),
            RenameTarget::Marker(id) => project
                .markers
                .iter()
                .find(|m| m.id == id)
                .is_some_and(|m| m.name != text)
                .then_some(EditCommand::RenameMarker { id, name: text }),
        };
        state.edits.extend(cmd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::project_with_assets;

    #[test]
    fn new_track_names_are_unused() {
        let mut p = project_with_assets();
        let n = next_track_name(&p, TrackKind::Audio);
        assert!(!p.tracks.iter().any(|t| t.name == n));
        p.tracks.push(Track {
            id: TrackId(99),
            kind: TrackKind::Audio,
            name: n.clone(),
            role: None,
            muted: false,
            solo: false,
            gain: 1.0,
        });
        let m = next_track_name(&p, TrackKind::Audio);
        assert_ne!(m, n);
        assert!(m.starts_with('A'));
    }
}
