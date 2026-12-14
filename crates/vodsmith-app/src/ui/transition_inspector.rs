//! Transition and video-fade inspector: a small popover like the
//! clip audio one. For a transition it shows the kind and the duration (and
//! the per-user default duration); for a video or overlay clip it shows the
//! fade in / out lengths with "Fade linked audio too".
//!
//! Each field commits one command when its edit ends (Enter or focus lost),
//! so one change is one undo step. Opened by a double-click on a transition
//! or a video clip, and by the transition menu's "Properties...".

use egui::{Align2, Frame, Id, Margin, Order, Pos2, RichText, Stroke, TextEdit, Ui};
use vodsmith_api::transitions::{
    build_remove_transition, build_set_clip_fades, build_set_transition,
};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{
    Clip, ClipId, Project, TrackKind, Transition, TransitionId, TransitionKind,
};
use vodsmith_core::time::{FrameRate, Ns, parse_time};

use super::timeline::transitions::{self, dissolve_refusal};
use super::{theme, widgets};

const WIDTH: f32 = 260.0;

/// A typed length: snapped to a frame, not negative.
fn parse_len(text: &str, fps: FrameRate) -> Result<Ns, String> {
    let t = parse_time(text, fps).map_err(|e| format!("{}: {}", e.input, e.reason))?;
    if t.0 < 0 {
        return Err("a length cannot be negative".into());
    }
    Ok(fps.snap(t))
}

/// The command for a typed transition duration. `Ok(None)`: unchanged.
pub fn duration_command(
    project: &Project,
    id: TransitionId,
    text: &str,
) -> Result<Option<EditCommand>, String> {
    let t = project.transition(id).ok_or("the transition is gone")?;
    let d = parse_len(text, project.settings.fps)?;
    if d.0 <= 0 {
        return Err("a transition lasts at least one frame".into());
    }
    if d == t.duration {
        return Ok(None);
    }
    build_set_transition(project, id, None, Some(d))
        .map(Some)
        .map_err(|e| e.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fade {
    In,
    Out,
}

/// The command for a typed video fade length. `Ok(None)`: unchanged.
pub fn fade_command(
    project: &Project,
    clip: ClipId,
    which: Fade,
    text: &str,
    link_audio: bool,
) -> Result<Option<EditCommand>, String> {
    let c = project.clip(clip).ok_or("the clip is gone")?;
    let d = parse_len(text, project.settings.fps)?;
    let current = match which {
        Fade::In => c.fade_in,
        Fade::Out => c.fade_out,
    };
    if d == current {
        return Ok(None);
    }
    let (fade_in, fade_out) = match which {
        Fade::In => (Some(d), None),
        Fade::Out => (None, Some(d)),
    };
    build_set_clip_fades(project, clip, fade_in, fade_out, !link_audio)
        .map(Some)
        .map_err(|e| e.to_string())
}

#[derive(Clone, Copy)]
enum Target {
    Transition(TransitionId),
    Clip(ClipId),
}

struct Open {
    target: Target,
    anchor: Pos2,
    /// Text while a field has focus.
    duration: Option<String>,
    fade_in: Option<String>,
    fade_out: Option<String>,
    default: Option<String>,
    link_audio: bool,
    error: Option<String>,
    /// Frame the popover opened on (the opening click must not close it).
    opened_on: u64,
}

#[derive(Default)]
pub struct TransitionInspector {
    open: Option<Open>,
}

fn is_fade_clip(project: &Project, clip: ClipId) -> bool {
    project.clip(clip).is_some_and(|c| {
        !c.is_title()
            && project
                .track(c.track)
                .is_some_and(|t| t.kind != TrackKind::Audio)
    })
}

impl TransitionInspector {
    fn start(&mut self, ctx: &egui::Context, target: Target, anchor: Pos2) {
        self.open = Some(Open {
            target,
            anchor,
            duration: None,
            fade_in: None,
            fade_out: None,
            default: None,
            link_audio: true,
            error: None,
            opened_on: ctx.cumulative_pass_nr(),
        });
    }

    /// Opens the popover for a transition. False when it does not exist.
    pub fn open_transition(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        id: TransitionId,
        anchor: Pos2,
    ) -> bool {
        if project.transition(id).is_none() {
            return false;
        }
        self.start(ctx, Target::Transition(id), anchor);
        true
    }

    /// Opens the fades popover for a video or overlay (non-title) clip.
    /// False, and closed, for any other clip.
    pub fn open_clip(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        clip: ClipId,
        anchor: Pos2,
    ) -> bool {
        if !is_fade_clip(project, clip) {
            return false;
        }
        self.start(ctx, Target::Clip(clip), anchor);
        true
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Shows the popover; returns the commands to run through the edit path.
    pub fn show(&mut self, ctx: &egui::Context, project: &Project) -> Vec<EditCommand> {
        let mut commands = Vec::new();
        let Some(st) = self.open.as_mut() else {
            return commands;
        };
        let gone = match st.target {
            Target::Transition(id) => project.transition(id).is_none(),
            Target::Clip(id) => !is_fade_clip(project, id),
        };
        if gone {
            // Removed (or undone away) while open.
            self.open = None;
            return commands;
        }
        let mut done = false;
        let area = egui::Area::new(Id::NULL.with("transition_inspector"))
            .order(Order::Foreground)
            .fixed_pos(st.anchor)
            .pivot(Align2::LEFT_TOP)
            .show(ctx, |ui| {
                Frame::popup(ui.style())
                    .fill(theme::SURFACE_2)
                    .stroke(Stroke::new(1.0, theme::BORDER))
                    .corner_radius(theme::R_BUTTON)
                    .inner_margin(Margin::same(theme::SP_12 as i8))
                    .show(ui, |ui| {
                        ui.set_width(WIDTH);
                        done = match st.target {
                            Target::Transition(id) => match project.transition(id) {
                                Some(t) => transition_body(ui, st, project, t, &mut commands),
                                None => true,
                            },
                            Target::Clip(id) => match project.clip(id) {
                                Some(c) => clip_body(ui, st, project, c, &mut commands),
                                None => true,
                            },
                        };
                    });
            });
        let outside_click = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !area.response.rect.contains(p))
        }) && ctx.cumulative_pass_nr() != st.opened_on;
        let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if done || outside_click || escape {
            self.open = None;
        }
        commands
    }
}

/// A time field that commits on focus loss. Returns the text to commit.
fn field(ui: &mut Ui, slot: &mut Option<String>, current: String, hint: &str) -> Option<String> {
    let mut text = slot.clone().unwrap_or(current);
    let resp = ui.add(
        TextEdit::singleline(&mut text)
            .font(theme::mono())
            .desired_width(110.0),
    );
    if resp.changed() {
        *slot = Some(text);
    }
    let commit = if resp.lost_focus() { slot.take() } else { None };
    resp.on_hover_text(hint);
    commit
}

const TIME_HINT: &str = "Timecode HH:MM:SS:FF, or seconds like 0.5s";

fn secs_of(d: Ns) -> String {
    format!("{:.2}s", d.0 as f64 / 1e9)
}

fn error_line(ui: &mut Ui, error: &Option<String>) {
    if let Some(e) = error {
        ui.label(
            RichText::new(e)
                .color(theme::EV_DEATH)
                .size(theme::LABEL_PX),
        );
    }
}

fn transition_body(
    ui: &mut Ui,
    st: &mut Open,
    project: &Project,
    t: &Transition,
    commands: &mut Vec<EditCommand>,
) -> bool {
    let fps = project.settings.fps;
    widgets::section_header(ui, "Transition");
    ui.label(RichText::new(transitions::label(t.kind, t.duration)).color(theme::TEXT));
    ui.add_space(theme::SP_8);
    egui::Grid::new("transition_grid")
        .num_columns(2)
        .spacing([theme::SP_12, theme::SP_8])
        .show(ui, |ui| {
            ui.label("Kind");
            ui.horizontal(|ui| {
                let refusal = dissolve_refusal(project, t.left, t.right);
                for (kind, name) in [
                    (TransitionKind::Dissolve, "Dissolve"),
                    (TransitionKind::DipToBlack, "Dip to black"),
                ] {
                    let why = (kind == TransitionKind::Dissolve && kind != t.kind)
                        .then_some(refusal.as_deref())
                        .flatten();
                    let r = ui.add_enabled(
                        why.is_none(),
                        egui::Button::selectable(t.kind == kind, name),
                    );
                    let r = match why {
                        Some(why) => r.on_disabled_hover_text(why),
                        None => r,
                    };
                    if r.clicked()
                        && kind != t.kind
                        && let Ok(c) = build_set_transition(project, t.id, Some(kind), None)
                    {
                        st.error = None;
                        commands.push(c);
                    }
                }
            });
            ui.end_row();

            ui.label("Duration");
            if let Some(text) = field(ui, &mut st.duration, t.duration.to_timecode(fps), TIME_HINT)
            {
                match duration_command(project, t.id, &text) {
                    Ok(c) => {
                        st.error = None;
                        commands.extend(c);
                    }
                    Err(e) => st.error = Some(e),
                }
            }
            ui.end_row();

            ui.label("Default");
            let default = transitions::default_duration(ui.ctx());
            if let Some(text) = field(
                ui,
                &mut st.default,
                default.to_timecode(fps),
                "The length of new transitions (Shift+D and the cut menu). Saved with your settings.",
            ) {
                match parse_len(&text, fps) {
                    Ok(d) if d.0 > 0 => {
                        st.error = None;
                        transitions::set_default_duration(ui.ctx(), d);
                    }
                    Ok(_) => st.error = Some("a transition lasts at least one frame".into()),
                    Err(e) => st.error = Some(e),
                }
            }
            ui.end_row();
        });
    if let Some((after, before)) = project.transition_handles(t) {
        ui.label(
            RichText::new(format!(
                "Spare footage: {} after the left clip, {} before the right",
                secs_of(after),
                secs_of(before)
            ))
            .color(theme::TEXT_MUTED)
            .size(theme::LABEL_PX),
        );
    }
    error_line(ui, &st.error);
    ui.add_space(theme::SP_8);
    ui.horizontal(|ui| {
        if widgets::button(ui, "Remove").clicked()
            && let Ok(c) = build_remove_transition(project, t.id)
        {
            commands.push(c);
        }
        widgets::button(ui, "Done").clicked()
    })
    .inner
}

fn clip_body(
    ui: &mut Ui,
    st: &mut Open,
    project: &Project,
    clip: &Clip,
    commands: &mut Vec<EditCommand>,
) -> bool {
    let fps = project.settings.fps;
    widgets::section_header(ui, "Clip fades");
    ui.label(RichText::new(clip.label.as_deref().unwrap_or("Clip")).color(theme::TEXT));
    ui.add_space(theme::SP_8);
    egui::Grid::new("clip_fades_grid")
        .num_columns(2)
        .spacing([theme::SP_12, theme::SP_8])
        .show(ui, |ui| {
            for (which, name) in [(Fade::In, "Fade in"), (Fade::Out, "Fade out")] {
                ui.label(name);
                let (slot, current) = match which {
                    Fade::In => (&mut st.fade_in, clip.fade_in),
                    Fade::Out => (&mut st.fade_out, clip.fade_out),
                };
                if let Some(text) = field(ui, slot, current.to_timecode(fps), TIME_HINT) {
                    match fade_command(project, clip.id, which, &text, st.link_audio) {
                        Ok(c) => {
                            st.error = None;
                            commands.extend(c);
                        }
                        Err(e) => st.error = Some(e),
                    }
                }
                ui.end_row();
            }
        });
    ui.checkbox(&mut st.link_audio, "Fade linked audio too");
    error_line(ui, &st.error);
    ui.add_space(theme::SP_8);
    ui.horizontal(|ui| {
        if widgets::button(ui, "Reset").clicked()
            && let Ok(c) = build_set_clip_fades(
                project,
                clip.id,
                Some(Ns::ZERO),
                Some(Ns::ZERO),
                !st.link_audio,
            )
        {
            commands.push(c);
        }
        widgets::button(ui, "Done").clicked()
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::LinkId;
    use vodsmith_core::testutil::{A1, V1, clip, insert, project_with_assets, run, secs};

    fn project() -> Project {
        let mut p = project_with_assets();
        let link = Some(LinkId(50));
        insert(
            &mut p,
            vec![
                Clip {
                    source_in: secs(10),
                    link_group: link,
                    ..clip(10, V1, secs(0), secs(10))
                },
                Clip {
                    source_in: secs(10),
                    ..clip(11, V1, secs(10), secs(10))
                },
                Clip {
                    link_group: link,
                    ..clip(20, A1, secs(0), secs(10))
                },
            ],
        );
        run(
            &mut p,
            EditCommand::AddTransition {
                track: V1,
                left: ClipId(10),
                right: ClipId(11),
                kind: TransitionKind::Dissolve,
                duration: secs(1),
            },
        );
        p
    }

    #[test]
    fn typed_duration_commits_only_a_valid_change() {
        let p = project();
        let id = p.transitions[0].id;
        assert_eq!(duration_command(&p, id, "1s").unwrap(), None);
        assert_eq!(
            duration_command(&p, id, "2s").unwrap(),
            Some(EditCommand::SetTransition {
                id,
                kind: None,
                duration: Some(secs(2))
            })
        );
        assert!(duration_command(&p, id, "soon").is_err());
        assert!(duration_command(&p, id, "-1s").is_err());
        assert!(duration_command(&p, id, "0s").is_err());
    }

    #[test]
    fn typed_fade_fades_the_linked_audio_unless_told_not_to() {
        let p = project();
        let c = fade_command(&p, ClipId(10), Fade::In, "0.5s", true)
            .unwrap()
            .unwrap();
        let EditCommand::Batch { commands } = c else {
            panic!("picture and audio in one step");
        };
        assert!(matches!(commands[0], EditCommand::SetClipFades { .. }));
        assert!(matches!(commands[1], EditCommand::SetClipAudio { .. }));
        let c = fade_command(&p, ClipId(10), Fade::In, "0.5s", false)
            .unwrap()
            .unwrap();
        assert!(matches!(c, EditCommand::SetClipFades { .. }));
        assert_eq!(
            fade_command(&p, ClipId(10), Fade::Out, "0s", true).unwrap(),
            None
        );
        assert!(fade_command(&p, ClipId(10), Fade::Out, "x", true).is_err());
    }

    #[test]
    fn only_video_and_overlay_media_clips_open_the_fades() {
        let p = project();
        assert!(is_fade_clip(&p, ClipId(10)));
        assert!(!is_fade_clip(&p, ClipId(20)), "audio has its own inspector");
        assert!(!is_fade_clip(&p, ClipId(999)));
    }
}
