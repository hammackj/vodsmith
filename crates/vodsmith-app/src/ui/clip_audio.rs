//! Clip audio inspector: a small popover with the gain (dB) and the
//! fade in / out durations (timecode fields) of one audio clip.
//!
//! Each field commits one `SetClipAudio` command when the edit ends (drag
//! released, Enter or focus lost), so one change is one undo step. The popover
//! is opened with [`ClipAudioInspector::open`]; the timeline calls it from a
//! double-click on an audio clip and from the clip context menu "Audio…".

use egui::{Align2, DragValue, Frame, Id, Margin, Order, Pos2, RichText, Stroke, TextEdit, Ui};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Clip, ClipId, EffectOwner, Project, TrackKind};
use vodsmith_core::time::{FrameRate, Ns, parse_time};

use super::gain::{MAX_DB, MIN_DB, db_to_gain, format_db, gain_to_db, parse_db};
use super::{theme, widgets};

const WIDTH: f32 = 240.0;

/// The command for a gain edit, `None` when nothing changed.
fn gain_command(clip: &Clip, db: f64) -> Option<EditCommand> {
    let gain = db_to_gain(db);
    ((gain - clip.gain).abs() > 1e-9).then(|| EditCommand::SetClipAudio {
        ids: vec![clip.id],
        gain: Some(gain),
        fade_in: None,
        fade_out: None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fade {
    In,
    Out,
}

/// The command for a typed fade length. `Ok(None)`: unchanged; `Err`: the
/// text is not a time.
fn fade_command(
    clip: &Clip,
    which: Fade,
    text: &str,
    fps: FrameRate,
) -> Result<Option<EditCommand>, String> {
    let t = parse_time(text, fps).map_err(|e| format!("{}: {}", e.input, e.reason))?;
    if t.0 < 0 {
        return Err("a fade cannot be negative".into());
    }
    let t = fps.snap(t);
    let current = match which {
        Fade::In => clip.fade_in,
        Fade::Out => clip.fade_out,
    };
    if t == current {
        return Ok(None);
    }
    let (fade_in, fade_out) = match which {
        Fade::In => (Some(t), None),
        Fade::Out => (None, Some(t)),
    };
    Ok(Some(EditCommand::SetClipAudio {
        ids: vec![clip.id],
        gain: None,
        fade_in,
        fade_out,
    }))
}

struct Open {
    clip: ClipId,
    anchor: Pos2,
    /// dB while a drag or a typed edit is in progress.
    gain_db: Option<f64>,
    /// Text while a field has focus.
    fade_in: Option<String>,
    fade_out: Option<String>,
    error: Option<String>,
    /// Frame the popover opened on (the opening click must not close it).
    opened_on: u64,
}

#[derive(Default)]
pub struct ClipAudioInspector {
    open: Option<Open>,
    /// `VODSMITH_DEV_CLIP_AUDIO`: open on the first audio clip once.
    dev_pending: bool,
}

impl ClipAudioInspector {
    pub fn new() -> Self {
        ClipAudioInspector {
            open: None,
            dev_pending: super::dev_flag("VODSMITH_DEV_CLIP_AUDIO"),
        }
    }

    /// Opens the popover for `clip` at `anchor` (screen position). Returns
    /// false, and stays closed, when `clip` is not an audio clip.
    pub fn open(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        clip: ClipId,
        anchor: Pos2,
    ) -> bool {
        if !is_audio_clip(project, clip) {
            return false;
        }
        self.open = Some(Open {
            clip,
            anchor,
            gain_db: None,
            fade_in: None,
            fade_out: None,
            error: None,
            opened_on: ctx.cumulative_pass_nr(),
        });
        true
    }

    /// Shows the popover; returns the commands to run through the edit path.
    pub fn show(&mut self, ctx: &egui::Context, project: &Project) -> Vec<EditCommand> {
        if self.dev_pending
            && let Some(c) = project.clips.iter().find(|c| is_audio_clip(project, c.id))
        {
            self.dev_pending = false;
            self.open(ctx, project, c.id, Pos2::new(420.0, 380.0));
        }
        let mut commands = Vec::new();
        let Some(st) = self.open.as_mut() else {
            return commands;
        };
        let Some(clip) = project.clip(st.clip) else {
            // Deleted (or undone away) while open.
            self.open = None;
            return commands;
        };
        let fps = project.settings.fps;
        let mut done = false;
        let area = egui::Area::new(Id::NULL.with("clip_audio"))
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
                        done = body(ui, st, clip, fps, project, &mut commands);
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

fn is_audio_clip(project: &Project, clip: ClipId) -> bool {
    project
        .clip(clip)
        .and_then(|c| project.track(c.track))
        .is_some_and(|t| t.kind == TrackKind::Audio)
}

/// The popover contents. Returns true when "Done" was pressed.
fn body(
    ui: &mut Ui,
    st: &mut Open,
    clip: &Clip,
    fps: FrameRate,
    project: &Project,
    commands: &mut Vec<EditCommand>,
) -> bool {
    widgets::section_header(ui, "Clip audio");
    ui.label(RichText::new(clip.label.as_deref().unwrap_or("Audio clip")).color(theme::TEXT));
    ui.add_space(theme::SP_8);

    egui::Grid::new("clip_audio_grid")
        .num_columns(2)
        .spacing([theme::SP_12, theme::SP_8])
        .show(ui, |ui| {
            ui.label("Gain");
            let mut db = st.gain_db.unwrap_or_else(|| gain_to_db(clip.gain));
            let resp = ui.add(
                DragValue::new(&mut db)
                    .range(MIN_DB..=MAX_DB)
                    .speed(0.2)
                    .custom_formatter(|v, _| format_db(v))
                    .custom_parser(parse_db)
                    .suffix(" dB"),
            );
            if resp.changed() {
                st.gain_db = Some(db);
            }
            if (resp.drag_stopped() || resp.lost_focus())
                && let Some(db) = st.gain_db.take()
            {
                commands.extend(gain_command(clip, db));
            }
            ui.end_row();

            fade_row(ui, "Fade in", Fade::In, clip, fps, st, commands);
            fade_row(ui, "Fade out", Fade::Out, clip, fps, st, commands);
        });
    if let Some(e) = &st.error {
        ui.label(
            RichText::new(e)
                .color(theme::EV_DEATH)
                .size(theme::LABEL_PX),
        );
    }
    super::effects::section(ui, project, EffectOwner::Clip(clip.id), commands);
    ui.add_space(theme::SP_8);
    ui.horizontal(|ui| {
        if widgets::button(ui, "Reset").clicked() {
            st.gain_db = None;
            st.error = None;
            commands.push(EditCommand::SetClipAudio {
                ids: vec![clip.id],
                gain: Some(1.0),
                fade_in: Some(Ns::ZERO),
                fade_out: Some(Ns::ZERO),
            });
        }
        widgets::button(ui, "Done").clicked()
    })
    .inner
}

fn fade_row(
    ui: &mut Ui,
    label: &str,
    which: Fade,
    clip: &Clip,
    fps: FrameRate,
    st: &mut Open,
    commands: &mut Vec<EditCommand>,
) {
    ui.label(label);
    let current = match which {
        Fade::In => clip.fade_in,
        Fade::Out => clip.fade_out,
    };
    let slot = match which {
        Fade::In => &mut st.fade_in,
        Fade::Out => &mut st.fade_out,
    };
    let mut text = slot.clone().unwrap_or_else(|| current.to_timecode(fps));
    let resp = ui.add(
        TextEdit::singleline(&mut text)
            .font(theme::mono())
            .desired_width(110.0),
    );
    if resp.changed() {
        *slot = Some(text.clone());
    }
    if resp.lost_focus()
        && let Some(text) = slot.take()
    {
        match fade_command(clip, which, &text, fps) {
            Ok(cmd) => {
                st.error = None;
                commands.extend(cmd);
            }
            Err(e) => st.error = Some(e),
        }
    }
    resp.on_hover_text("Timecode HH:MM:SS:FF, or seconds like 0.5s");
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::{A1, FPS, clip, secs};

    fn audio_clip() -> Clip {
        clip(10, A1, secs(0), secs(10))
    }

    #[test]
    fn gain_command_only_when_changed() {
        let c = audio_clip();
        assert!(gain_command(&c, 0.0).is_none());
        let Some(EditCommand::SetClipAudio { ids, gain, .. }) = gain_command(&c, -6.0) else {
            panic!("expected a command");
        };
        assert_eq!(ids, vec![c.id]);
        assert!((gain.unwrap() - 0.501_187).abs() < 1e-5);
        let Some(EditCommand::SetClipAudio { gain, .. }) = gain_command(&c, MIN_DB) else {
            panic!("expected a command");
        };
        assert_eq!(gain, Some(0.0));
    }

    #[test]
    fn fade_text_parses_and_reports_errors() {
        let c = audio_clip();
        let cmd = fade_command(&c, Fade::In, "0.5s", FPS).unwrap().unwrap();
        let EditCommand::SetClipAudio {
            fade_in, fade_out, ..
        } = cmd
        else {
            panic!("expected SetClipAudio");
        };
        assert_eq!(fade_in, Some(FPS.snap(Ns::from_secs_f64(0.5))));
        assert_eq!(fade_out, None);
        assert!(
            fade_command(&c, Fade::Out, "00:00:00:00", FPS)
                .unwrap()
                .is_none()
        );
        assert!(fade_command(&c, Fade::Out, "soon", FPS).is_err());
        assert!(fade_command(&c, Fade::In, "-1s", FPS).is_err());
    }
}
