//! Transitions on the timeline: the box drawn on a cut,
//! hit testing, the edge drag, the right-click menus and the per-user
//! default duration.
//!
//! The timeline never mutates the project: the menus and the drag queue
//! `EditCommand`s built with the same `vodsmith_api::transitions::build_*`
//! functions the CLI and the agent use.

use egui::{
    Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, StrokeKind, Ui, pos2, vec2,
};
use vodsmith_api::transitions::{
    build_add_transition, build_remove_transition, build_set_transition,
};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::TransitionKind;
use vodsmith_core::model::{ClipId, Project, TrackId, TrackKind, Transition, TransitionId};
use vodsmith_core::time::{FrameRate, Ns};

use super::geometry::{EDGE_ZONE_PX, LaneKind, TimelineView};
use super::selection::Selection;
use crate::ui::theme;

/// Default length of a new transition: one second.
pub const DEFAULT_DURATION: Ns = Ns(1_000_000_000);
/// The lengths the menus offer besides the default.
pub const MENU_DURATIONS: [(&str, Ns); 3] = [
    ("0.5 s", Ns(500_000_000)),
    ("1 s", Ns(1_000_000_000)),
    ("2 s", Ns(2_000_000_000)),
];
/// Boxes with a half-width under this get no hit area (the cut's own edge
/// zone would overlap their resize zones) and no label.
const MIN_HALF_W: f32 = 10.0;
/// Grab width of the box's two edges.
const EDGE_GRAB_PX: f32 = 4.0;
/// Width needed for the "Dissolve 1.0s" label.
const LABEL_MIN_W: f32 = 84.0;

fn pref_id() -> egui::Id {
    // Saved in egui memory under its pre-rename (Cutline) id: keep it.
    egui::Id::NULL.with("cutline_default_transition_duration")
}

/// The default duration of a new transition: a per-user setting that egui
/// persists with the rest of its memory (like the Kdenlive wheel).
pub fn default_duration(ctx: &egui::Context) -> Ns {
    ctx.data_mut(|d| d.get_persisted::<i64>(pref_id()))
        .filter(|n| *n > 0)
        .map_or(DEFAULT_DURATION, Ns)
}

pub fn set_default_duration(ctx: &egui::Context, d: Ns) {
    if d.0 > 0 {
        ctx.data_mut(|data| data.insert_persisted(pref_id(), d.0));
    }
}

/// "1.0s": seconds with one decimal.
pub fn secs_text(d: Ns) -> String {
    format!("{:.1}s", d.0 as f64 / 1e9)
}

pub fn kind_word(kind: TransitionKind) -> &'static str {
    match kind {
        TransitionKind::Dissolve => "Dissolve",
        TransitionKind::DipToBlack => "Dip to black",
    }
}

/// "Dissolve 1.0s".
pub fn label(kind: TransitionKind, duration: Ns) -> String {
    format!("{} {}", kind_word(kind), secs_text(duration))
}

/// A cut between two adjacent media clips of a video track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub track: TrackId,
    pub left: ClipId,
    pub right: ClipId,
    /// The right clip's start.
    pub at: Ns,
}

/// The cuts of a video track in time order.
pub fn cuts_on(project: &Project, track: TrackId) -> Vec<Cut> {
    if project
        .track(track)
        .is_none_or(|t| t.kind != TrackKind::Video)
    {
        return Vec::new();
    }
    let fps = project.settings.fps;
    let media: Vec<_> = project
        .clips_on_track(track)
        .iter()
        .filter(|c| !c.is_title())
        .collect();
    media
        .windows(2)
        .filter(|w| {
            fps.ns_to_frame_round(w[0].timeline_end()) == fps.ns_to_frame_round(w[1].timeline_start)
        })
        .map(|w| Cut {
            track,
            left: w[0].id,
            right: w[1].id,
            at: w[1].timeline_start,
        })
        .collect()
}

/// The cut of `track` nearest to `at`.
pub fn nearest_cut(project: &Project, track: TrackId, at: Ns) -> Option<Cut> {
    cuts_on(project, track)
        .into_iter()
        .min_by_key(|c| (c.at.0 - at.0).abs())
}

/// The cut under canvas point `p` (within the clip edge zone), on a video
/// lane.
pub fn cut_at(project: &Project, view: &TimelineView, p: Pos2) -> Option<Cut> {
    let lane = view.lane_at(p.y)?;
    let LaneKind::Track(track) = lane.kind else {
        return None;
    };
    cuts_on(project, track)
        .into_iter()
        .find(|c| (view.x_for(c.at) - p.x).abs() <= EDGE_ZONE_PX)
}

/// The track a keyboard transition goes on: the video track of the selected
/// clip, else the first video track.
pub fn target_track(project: &Project, sel: &Selection) -> Option<TrackId> {
    sel.clips
        .iter()
        .filter_map(|id| project.clip(*id))
        .find(|c| {
            project
                .track(c.track)
                .is_some_and(|t| t.kind == TrackKind::Video)
        })
        .map(|c| c.track)
        .or_else(|| {
            project
                .tracks
                .iter()
                .find(|t| t.kind == TrackKind::Video)
                .map(|t| t.id)
        })
}

/// Shift+D: a transition of `duration` at the cut nearest the playhead on
/// the selected video track.
pub fn add_at_playhead(
    project: &Project,
    sel: &Selection,
    playhead: Ns,
    kind: TransitionKind,
    duration: Ns,
) -> Result<EditCommand, String> {
    let track = target_track(project, sel).ok_or("There is no video track")?;
    let cut = nearest_cut(project, track, playhead)
        .ok_or("The video track has no cut between two clips")?;
    if project.transition_at_cut(track, cut.at).is_some() {
        return Err("That cut already has a transition".into());
    }
    build_add_transition(project, Some(track), cut.at, kind, Some(duration))
        .map_err(|e| e.to_string())
}

/// Why a dissolve is refused at this cut, `None` when it is possible.
pub fn dissolve_refusal(project: &Project, left: ClipId, right: ClipId) -> Option<String> {
    let max = project.max_transition_duration(TransitionKind::Dissolve, left, right)?;
    if max > Ns::ZERO {
        return None;
    }
    let (_, after) = project.clip_handles(left)?;
    let (before, _) = project.clip_handles(right)?;
    let frame = project.settings.fps.frame_to_ns(1);
    Some(match (after < frame, before < frame) {
        (true, true) => "No spare footage after the left clip or before the right one",
        (true, false) => "No spare footage after the left clip",
        _ => "No spare footage before the right clip",
    })
    .map(|why| format!("{why}: a dissolve needs some (try dip to black)"))
}

/// The box's canvas x range for a transition of `duration`, centred on the
/// cut.
pub fn box_x(
    view: &TimelineView,
    project: &Project,
    t: &Transition,
    duration: Ns,
) -> Option<(f32, f32)> {
    let cut = project.clip(t.right)?.timeline_start;
    let c = view.x_for(cut);
    let half = (duration.0 as f64 / view.ns_per_px / 2.0) as f32;
    Some((c - half, c + half))
}

/// What the pointer is on: the box, or one of its two edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxHit {
    Body,
    Edge,
}

/// The transition under canvas point `p`. The cut itself (the clips' edge
/// zone) is left to the clips so the cut stays trimmable.
pub fn hit(project: &Project, view: &TimelineView, p: Pos2) -> Option<(TransitionId, BoxHit)> {
    let lane = view.lane_at(p.y)?;
    let LaneKind::Track(track) = lane.kind else {
        return None;
    };
    for t in project.transitions.iter().filter(|t| t.track == track) {
        let Some((x0, x1)) = box_x(view, project, t, t.duration) else {
            continue;
        };
        let cut = (x0 + x1) / 2.0;
        if (x1 - x0) / 2.0 < MIN_HALF_W || (p.x - cut).abs() <= EDGE_ZONE_PX {
            continue;
        }
        if (p.x - x0).abs() <= EDGE_GRAB_PX || (p.x - x1).abs() <= EDGE_GRAB_PX {
            return Some((t.id, BoxHit::Edge));
        }
        if p.x > x0 && p.x < x1 {
            return Some((t.id, BoxHit::Body));
        }
    }
    None
}

/// The transition the cut at `cut` carries, if any.
pub fn at_cut<'a>(project: &'a Project, cut: &Cut) -> Option<&'a Transition> {
    project.transition_at_cut(cut.track, cut.at)
}

/// The duration for an edge dragged to canvas x `x`: twice the distance
/// from the cut, snapped to frames and limited to what the clips and
/// handles allow (the preview shows the limit).
pub fn duration_for_drag(
    project: &Project,
    view: &TimelineView,
    t: &Transition,
    x: f32,
    fps: FrameRate,
) -> Ns {
    let Some(cut) = project.clip(t.right).map(|c| view.x_for(c.timeline_start)) else {
        return t.duration;
    };
    let want = Ns((f64::from((x - cut).abs()) * 2.0 * view.ns_per_px).round() as i64);
    let max = project
        .max_transition_duration(t.kind, t.left, t.right)
        .unwrap_or(t.duration);
    let min = fps.frame_to_ns(1);
    fps.snap(want).clamp(min, max.max(min))
}

/// The command of a finished edge drag, `None` when nothing changed.
pub fn drag_command(project: &Project, id: TransitionId, to: Ns) -> Option<EditCommand> {
    let t = project.transition(id)?;
    if t.duration == to {
        return None;
    }
    build_set_transition(project, id, None, Some(to)).ok()
}

/// Draws every transition box. `ghost` is a drag in progress.
pub fn draw(
    body: &Painter,
    origin: Pos2,
    view: &TimelineView,
    project: &Project,
    selection: &Selection,
    ghost: Option<(TransitionId, Ns)>,
) {
    for t in &project.transitions {
        let Some(lane) = view.lane_for_track(t.track) else {
            continue;
        };
        let duration = ghost
            .filter(|(id, _)| *id == t.id)
            .map_or(t.duration, |(_, d)| d);
        let Some((x0, x1)) = box_x(view, project, t, duration) else {
            continue;
        };
        if x1 < view.header_w || x0 > view.width {
            continue;
        }
        let rect = Rect::from_min_max(
            pos2(origin.x + x0, origin.y + lane.top + 3.0),
            pos2(origin.x + x1.max(x0 + 1.0), origin.y + lane.bottom() - 3.0),
        );
        let selected = selection.transition == Some(t.id);
        let dragging = ghost.is_some_and(|(id, _)| id == t.id);
        let line = if selected || dragging {
            theme::ACCENT
        } else {
            Color32::from_white_alpha(210)
        };
        let fill = match t.kind {
            TransitionKind::Dissolve => Color32::from_white_alpha(70),
            TransitionKind::DipToBlack => Color32::from_black_alpha(150),
        };
        body.rect(
            rect,
            CornerRadius::same(theme::R_CLIP),
            fill,
            Stroke::new(if selected || dragging { 2.0 } else { 1.0 }, line),
            StrokeKind::Inside,
        );
        // The shape of the effect, so the kind does not rely on colour: a
        // cross for a dissolve, a V (down to black and up) for a dip.
        let shape = Stroke::new(1.0, line.gamma_multiply(0.8));
        let (l, r) = (rect.shrink(2.0).left_top(), rect.shrink(2.0).right_top());
        let (lb, rb) = (
            rect.shrink(2.0).left_bottom(),
            rect.shrink(2.0).right_bottom(),
        );
        let clipped = body.with_clip_rect(rect.shrink(1.0));
        match t.kind {
            TransitionKind::Dissolve => {
                clipped.line_segment([l, rb], shape);
                clipped.line_segment([lb, r], shape);
            }
            TransitionKind::DipToBlack => {
                let m = pos2(rect.center().x, rect.max.y - 2.0);
                clipped.line_segment([l, m], shape);
                clipped.line_segment([m, r], shape);
            }
        }
        if rect.width() >= LABEL_MIN_W {
            let text = label(t.kind, duration);
            let pos = rect.center_top() + vec2(0.0, 4.0);
            clipped.text(
                pos + vec2(1.0, 1.0),
                Align2::CENTER_TOP,
                &text,
                FontId::proportional(theme::LABEL_PX),
                Color32::BLACK,
            );
            clipped.text(
                pos,
                Align2::CENTER_TOP,
                &text,
                FontId::proportional(theme::LABEL_PX),
                theme::TEXT,
            );
        }
    }
}

/// What a menu asked for.
#[derive(Default)]
pub struct MenuOut {
    pub edits: Vec<EditCommand>,
    /// Open the inspector for this transition.
    pub open: Option<TransitionId>,
    /// Refusals to show as a toast-like note under the menu.
    pub notes: Vec<String>,
}

fn duration_items(ui: &mut Ui, default: Ns, mut pick: impl FnMut(Ns)) {
    for (name, d) in MENU_DURATIONS {
        if ui.button(name).clicked() {
            pick(d);
            ui.close();
        }
    }
    if ui
        .button(format!("Default ({})", secs_text(default)))
        .clicked()
    {
        pick(default);
        ui.close();
    }
}

/// The "Default duration" submenu: sets the per-user default.
pub fn default_duration_menu(ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let current = default_duration(&ctx);
    ui.menu_button(format!("Default duration ({})", secs_text(current)), |ui| {
        for (name, d) in MENU_DURATIONS {
            if ui.radio(current == d, name).clicked() {
                set_default_duration(&ctx, d);
                ui.close();
            }
        }
    });
}

/// The right-click menu on a cut without a transition.
pub fn cut_menu(ui: &mut Ui, project: &Project, cut: &Cut, out: &mut MenuOut) {
    let default = default_duration(ui.ctx());
    let refusal = dissolve_refusal(project, cut.left, cut.right);
    for (kind, name) in [
        (TransitionKind::Dissolve, "Add dissolve"),
        (TransitionKind::DipToBlack, "Add dip to black"),
    ] {
        let why = (kind == TransitionKind::Dissolve)
            .then_some(refusal.as_deref())
            .flatten();
        let inner = ui.add_enabled_ui(why.is_none(), |ui| {
            ui.menu_button(name, |ui| {
                duration_items(ui, default, |d| {
                    match build_add_transition(project, Some(cut.track), cut.at, kind, Some(d)) {
                        Ok(c) => out.edits.push(c),
                        Err(e) => out.notes.push(e.to_string()),
                    }
                });
            });
        });
        if let Some(why) = why {
            inner.response.on_disabled_hover_text(why);
        }
    }
    ui.separator();
    default_duration_menu(ui);
}

/// The right-click menu on a transition.
pub fn transition_menu(ui: &mut Ui, project: &Project, t: &Transition, out: &mut MenuOut) {
    let default = default_duration(ui.ctx());
    ui.label(label(t.kind, t.duration));
    ui.separator();
    let (other, name) = match t.kind {
        TransitionKind::Dissolve => (TransitionKind::DipToBlack, "Change to dip to black"),
        TransitionKind::DipToBlack => (TransitionKind::Dissolve, "Change to dissolve"),
    };
    let why = (other == TransitionKind::Dissolve)
        .then(|| dissolve_refusal(project, t.left, t.right))
        .flatten();
    let item = ui.add_enabled(why.is_none(), egui::Button::new(name));
    let item = match &why {
        Some(why) => item.on_disabled_hover_text(why),
        None => item,
    };
    if item.clicked() {
        if let Ok(c) = build_set_transition(project, t.id, Some(other), None) {
            out.edits.push(c);
        }
        ui.close();
    }
    ui.menu_button("Duration", |ui| {
        duration_items(ui, default, |d| {
            if let Ok(c) = build_set_transition(project, t.id, None, Some(d)) {
                out.edits.push(c);
            }
        });
    });
    if ui.button("Properties\u{2026}").clicked() {
        out.open = Some(t.id);
        ui.close();
    }
    if ui
        .add(egui::Button::new("Remove transition").shortcut_text("Del"))
        .clicked()
    {
        if let Ok(c) = build_remove_transition(project, t.id) {
            out.edits.push(c);
        }
        ui.close();
    }
    ui.separator();
    default_duration_menu(ui);
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::model::Clip;
    use vodsmith_core::model::TransitionId;
    use vodsmith_core::testutil::{FPS, V1, clip, insert, project_with_assets, run, secs};

    fn vclip(id: u64, start: Ns, dur: Ns, source_in: Ns) -> Clip {
        Clip {
            source_in,
            ..clip(id, V1, start, dur)
        }
    }

    /// V1: c10 [0,10) of GAME from 10 s, c11 [10,20) from 10 s (a split
    /// cut with handles), c12 [20,25) from 30 s.
    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                vclip(10, secs(0), secs(10), secs(10)),
                vclip(11, secs(10), secs(10), secs(10)),
                vclip(12, secs(20), secs(5), secs(30)),
            ],
        );
        p
    }

    fn view(p: &Project) -> TimelineView {
        let mut v = TimelineView::new(FPS);
        v.width = 1120.0;
        v.ns_per_px = 10_000_000.0; // 100 px per second
        v.layout_lanes(p);
        v
    }

    fn with_transition(p: &mut Project, kind: TransitionKind, d: Ns) -> TransitionId {
        run(
            p,
            EditCommand::AddTransition {
                track: V1,
                left: ClipId(10),
                right: ClipId(11),
                kind,
                duration: d,
            },
        );
        p.transitions[0].id
    }

    #[test]
    fn default_duration_is_one_second_and_round_trips() {
        let ctx = egui::Context::default();
        assert_eq!(default_duration(&ctx), secs(1));
        set_default_duration(&ctx, secs(2));
        assert_eq!(default_duration(&ctx), secs(2));
        set_default_duration(&ctx, Ns::ZERO);
        assert_eq!(default_duration(&ctx), secs(2), "zero is ignored");
    }

    #[test]
    fn label_and_cuts() {
        assert_eq!(label(TransitionKind::Dissolve, secs(1)), "Dissolve 1.0s");
        assert_eq!(
            label(TransitionKind::DipToBlack, Ns(500_000_000)),
            "Dip to black 0.5s"
        );
        let p = base();
        let cuts = cuts_on(&p, V1);
        assert_eq!(cuts.len(), 2);
        assert_eq!(cuts[0].at, secs(10));
        assert_eq!(nearest_cut(&p, V1, secs(18)).unwrap().at, secs(20));
        let v = view(&p);
        let lane = *v.lane_for_track(V1).unwrap();
        let y = lane.top + 20.0;
        assert_eq!(
            cut_at(&p, &v, pos2(v.x_for(secs(10)) + 3.0, y)).map(|c| c.right),
            Some(ClipId(11))
        );
        assert_eq!(cut_at(&p, &v, pos2(v.x_for(secs(10)) + 30.0, y)), None);
    }

    #[test]
    fn box_is_centred_on_the_cut_and_hits_body_then_edges() {
        let mut p = base();
        let id = with_transition(&mut p, TransitionKind::Dissolve, secs(2));
        let v = view(&p);
        let t = p.transition(id).unwrap();
        let (x0, x1) = box_x(&v, &p, t, t.duration).unwrap();
        let cut = v.x_for(secs(10));
        assert!((x0 - (cut - 100.0)).abs() < 0.01 && (x1 - (cut + 100.0)).abs() < 0.01);
        let y = v.lane_for_track(V1).unwrap().top + 20.0;
        assert_eq!(hit(&p, &v, pos2(cut + 40.0, y)), Some((id, BoxHit::Body)));
        assert_eq!(hit(&p, &v, pos2(x1 - 2.0, y)), Some((id, BoxHit::Edge)));
        assert_eq!(hit(&p, &v, pos2(x0 + 1.0, y)), Some((id, BoxHit::Edge)));
        // The cut itself is left to the clip edge, outside is empty.
        assert_eq!(hit(&p, &v, pos2(cut + 2.0, y)), None);
        assert_eq!(hit(&p, &v, pos2(x1 + 30.0, y)), None);
    }

    #[test]
    fn a_tiny_box_gets_no_hit_area() {
        let mut p = base();
        with_transition(&mut p, TransitionKind::DipToBlack, secs(1));
        let mut v = view(&p);
        v.ns_per_px = 200_000_000.0; // 5 px per second: a 2.5 px half width
        let y = v.lane_for_track(V1).unwrap().top + 20.0;
        assert_eq!(hit(&p, &v, pos2(v.x_for(secs(10)) + 2.0, y)), None);
    }

    #[test]
    fn drag_doubles_the_distance_snaps_and_clamps_to_handles() {
        let mut p = base();
        let id = with_transition(&mut p, TransitionKind::Dissolve, secs(1));
        let v = view(&p);
        let t = p.transition(id).unwrap().clone();
        let cut = v.x_for(secs(10));
        // 50 px from the cut is a 1 s transition; 80 px is 1.6 s.
        assert_eq!(duration_for_drag(&p, &v, &t, cut + 50.0, FPS), secs(1));
        let d = duration_for_drag(&p, &v, &t, cut - 80.0, FPS);
        assert_eq!(d, FPS.snap(Ns::from_secs_f64(1.6)));
        // Handles: c10 has 20 s after its out point, c11 10 s before its
        // in point, so a dissolve fits 2 * 10 s at most; a huge drag clamps.
        let big = duration_for_drag(&p, &v, &t, cut + 5000.0, FPS);
        assert_eq!(
            big,
            p.max_transition_duration(TransitionKind::Dissolve, t.left, t.right)
                .unwrap()
        );
        assert!(big < secs(21));
        // Never below one frame.
        assert_eq!(duration_for_drag(&p, &v, &t, cut, FPS), FPS.frame_to_ns(1));
    }

    #[test]
    fn drag_command_only_when_changed() {
        let mut p = base();
        let id = with_transition(&mut p, TransitionKind::Dissolve, secs(1));
        assert!(drag_command(&p, id, secs(1)).is_none());
        assert_eq!(
            drag_command(&p, id, secs(2)),
            Some(EditCommand::SetTransition {
                id,
                kind: None,
                duration: Some(secs(2))
            })
        );
    }

    #[test]
    fn shift_d_picks_the_nearest_cut_of_the_selected_track() {
        let p = base();
        let sel = Selection::default();
        let c = add_at_playhead(&p, &sel, secs(18), TransitionKind::Dissolve, secs(1)).unwrap();
        let EditCommand::AddTransition {
            left,
            right,
            duration,
            ..
        } = c
        else {
            panic!("expected AddTransition");
        };
        assert_eq!((left, right, duration), (ClipId(11), ClipId(12), secs(1)));
        let c = add_at_playhead(&p, &sel, secs(3), TransitionKind::Dissolve, secs(2)).unwrap();
        assert!(matches!(
            c,
            EditCommand::AddTransition {
                left: ClipId(10),
                duration,
                ..
            } if duration == secs(2)
        ));
    }

    #[test]
    fn shift_d_refuses_when_there_is_nothing_to_do() {
        let mut p = base();
        with_transition(&mut p, TransitionKind::Dissolve, secs(1));
        let sel = Selection::default();
        assert!(add_at_playhead(&p, &sel, secs(10), TransitionKind::Dissolve, secs(1)).is_err());
        let mut one = project_with_assets();
        insert(&mut one, vec![vclip(10, secs(0), secs(5), secs(0))]);
        assert!(add_at_playhead(&one, &sel, secs(1), TransitionKind::Dissolve, secs(1)).is_err());
    }

    #[test]
    fn dissolve_refusal_names_the_missing_side() {
        let mut p = project_with_assets();
        let asset = p
            .assets
            .iter()
            .find(|a| a.id == vodsmith_core::testutil::GAME)
            .unwrap()
            .duration;
        // Left clip runs to the end of its asset: no handle after it.
        insert(
            &mut p,
            vec![
                vclip(10, secs(0), asset - secs(5), secs(5)),
                vclip(11, asset - secs(5), secs(5), secs(5)),
            ],
        );
        let why = dissolve_refusal(&p, ClipId(10), ClipId(11)).expect("refused");
        assert!(why.contains("after the left clip"), "{why}");
        assert!(why.contains("dip to black"), "{why}");
        // A split cut has both handles.
        assert!(dissolve_refusal(&base(), ClipId(10), ClipId(11)).is_none());
    }
}
