//! Debug hooks (`VODSMITH_DEV_*`, see [`crate::ui::dev_var`]): scripted
//! transport actions and edits, injected pointer gestures and timed
//! screenshots, so a run can be checked without a mouse.

use super::*;

/// Debug hooks (`VODSMITH_DEV_*` env vars) so a run can be verified without a
/// mouse: autoplay after load, and a timed list of transport actions. Off in
/// release builds without the `dev-hooks` feature ([`crate::ui::dev_var`]).
#[derive(Default)]
pub(super) struct DevHooks {
    pub(super) autoplay: bool,
    /// `(seconds after load, step)`, sorted.
    script: Vec<(f64, DevStep)>,
    pub(super) loaded_at: Option<Instant>,
    /// `VODSMITH_DEV_SHOT=<dir>`: save viewport screenshots as PPM files
    /// (works with a locked desktop session, unlike spectacle).
    pub(super) shot_dir: Option<PathBuf>,
    /// Seconds after load at which to take screenshots.
    shots: Vec<f64>,
    shot_n: u32,
    /// `VODSMITH_DEV_MOUSE`: scripted pointer gestures, `(seconds, gesture)`.
    mouse: Vec<(f64, DevMouse)>,
    /// Pointer events still to inject, one group per frame.
    mouse_frames: std::collections::VecDeque<(Vec<egui::Event>, egui::Modifiers)>,
}

/// A scripted pointer gesture in screen points.
#[derive(Clone, Debug, PartialEq)]
enum DevMouse {
    Drag {
        from: egui::Pos2,
        to: egui::Pos2,
        alt: bool,
    },
    Click(egui::Pos2, egui::PointerButton),
    DoubleClick(egui::Pos2),
}

/// `"9:drag=300,700,420,700:alt;12:click=100,200;13:rclick=100,200"`.
fn parse_mouse(s: &str) -> Vec<(f64, DevMouse)> {
    let mut out: Vec<(f64, DevMouse)> = s
        .split(';')
        .filter_map(|item| {
            let mut parts = item.split(':');
            let t: f64 = parts.next()?.trim().parse().ok()?;
            let (kind, args) = parts.next()?.split_once('=')?;
            let alt = parts.next() == Some("alt");
            let n: Vec<f32> = args
                .split(',')
                .filter_map(|v| v.trim().parse().ok())
                .collect();
            let pt = |i: usize| Some(egui::pos2(*n.get(i)?, *n.get(i + 1)?));
            let m = match kind {
                "drag" => DevMouse::Drag {
                    from: pt(0)?,
                    to: pt(2)?,
                    alt,
                },
                "click" => DevMouse::Click(pt(0)?, egui::PointerButton::Primary),
                "rclick" => DevMouse::Click(pt(0)?, egui::PointerButton::Secondary),
                "dclick" => DevMouse::DoubleClick(pt(0)?),
                _ => return None,
            };
            Some((t, m))
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

impl DevMouse {
    /// The per-frame event groups for this gesture.
    fn frames(&self) -> Vec<(Vec<egui::Event>, egui::Modifiers)> {
        use egui::{Event, PointerButton::Primary};
        let none = egui::Modifiers::NONE;
        let press = |pos, button, pressed, modifiers| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers,
        };
        match self {
            DevMouse::Drag { from, to, alt } => {
                let mods = egui::Modifiers { alt: *alt, ..none };
                let mut f = vec![
                    (vec![Event::PointerMoved(*from)], mods),
                    (vec![press(*from, Primary, true, mods)], mods),
                ];
                for i in 1..=8 {
                    let p = from.lerp(*to, i as f32 / 8.0);
                    f.push((vec![Event::PointerMoved(p)], mods));
                }
                f.push((vec![press(*to, Primary, false, mods)], mods));
                f.push((vec![], none));
                f
            }
            DevMouse::Click(p, b) => vec![
                (vec![Event::PointerMoved(*p)], none),
                (vec![press(*p, *b, true, none)], none),
                (vec![press(*p, *b, false, none)], none),
            ],
            DevMouse::DoubleClick(p) => vec![
                (vec![Event::PointerMoved(*p)], none),
                (vec![press(*p, Primary, true, none)], none),
                (vec![press(*p, Primary, false, none)], none),
                (vec![press(*p, Primary, true, none)], none),
                (vec![press(*p, Primary, false, none)], none),
            ],
        }
    }
}

impl DevHooks {
    pub(super) fn from_env() -> Self {
        let autoplay = crate::ui::dev_flag("VODSMITH_DEV_AUTOPLAY");
        let script = crate::ui::dev_var("VODSMITH_DEV_SCRIPT")
            .map(|v| parse_script(&v))
            .unwrap_or_default();
        DevHooks {
            autoplay,
            script,
            loaded_at: None,
            shot_dir: crate::ui::dev_var("VODSMITH_DEV_SHOT").map(PathBuf::from),
            shots: crate::ui::dev_var("VODSMITH_DEV_SHOT_AT")
                .map(|v| v.split(',').filter_map(|t| t.trim().parse().ok()).collect())
                .unwrap_or_default(),
            shot_n: 0,
            mouse: crate::ui::dev_var("VODSMITH_DEV_MOUSE")
                .map(|v| parse_mouse(&v))
                .unwrap_or_default(),
            mouse_frames: Default::default(),
        }
    }
}

/// One scripted debug step.
#[derive(Clone, Debug, PartialEq)]
enum DevStep {
    Act(Action),
    /// Select these clips (raw ids).
    Select(Vec<u64>),
    /// Put the playhead here (seconds).
    Playhead(f64),
    /// Press this key once (`key=Delete`).
    Key(egui::Key),
    /// Open the Export dialog.
    Export,
    /// Toggle the Episode panel.
    EpisodePanel,
}

/// `"2:fwd,4:fwd,6:stop,7:step=-1,8:sec=2,9:rev,10:play"`, plus edits:
/// `split del ripple lift dup link unlink marker chapter undo redo`,
/// `markin markout clearin clearout clearmarks markclip export`, `sel=10+11` (select clips) and `at=2.5` (playhead, seconds).
fn parse_script(s: &str) -> Vec<(f64, DevStep)> {
    let mut out: Vec<(f64, DevStep)> = s
        .split(',')
        .filter_map(|item| {
            let (t, a) = item.split_once(':')?;
            let act = |a| Some(DevStep::Act(a));
            let step = match a.trim() {
                "play" | "pause" => act(Action::PlayPause),
                "fwd" => act(Action::ShuttleForward),
                "rev" => act(Action::ShuttleReverse),
                "stop" => act(Action::Stop),
                "split" => act(Action::Edit(EditOp::Split)),
                "del" => act(Action::Edit(EditOp::Delete)),
                "ripple" => act(Action::Edit(EditOp::RippleDelete)),
                "lift" => act(Action::Edit(EditOp::Lift)),
                "dup" => act(Action::Edit(EditOp::Duplicate)),
                "link" => act(Action::Edit(EditOp::Link)),
                "unlink" => act(Action::Edit(EditOp::Unlink)),
                "marker" => act(Action::Edit(EditOp::AddMarker)),
                "chapter" => act(Action::Edit(EditOp::AddChapter)),
                "title" => act(Action::Edit(EditOp::AddTitle)),
                "prevev" => act(Action::PrevEvent),
                "nextev" => act(Action::NextEvent),
                "markin" => act(Action::Mark(MarkOp::SetIn)),
                "markout" => act(Action::Mark(MarkOp::SetOut)),
                "clearin" => act(Action::Mark(MarkOp::ClearIn)),
                "clearout" => act(Action::Mark(MarkOp::ClearOut)),
                "clearmarks" => act(Action::Mark(MarkOp::ClearBoth)),
                "markclip" => act(Action::Mark(MarkOp::MarkClip)),
                "export" => Some(DevStep::Export),
                "undo" => act(Action::Undo),
                "redo" => act(Action::Redo),
                "close" => act(Action::CloseEpisode),
                "grab" => act(Action::GrabFrame),
                "episode" => Some(DevStep::EpisodePanel),
                x => {
                    let (k, v) = x.split_once('=')?;
                    match k {
                        "step" => act(Action::Step(v.parse().ok()?)),
                        "sec" => act(Action::Seconds(v.parse().ok()?)),
                        "sel" => Some(DevStep::Select(
                            v.split('+').filter_map(|i| i.parse().ok()).collect(),
                        )),
                        "at" => Some(DevStep::Playhead(v.parse().ok()?)),
                        "key" => Some(DevStep::Key(egui::Key::from_name(v)?)),
                        _ => None,
                    }
                }
            }?;
            Some((t.trim().parse().ok()?, step))
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

impl VodsmithApp {
    pub(super) fn run_dev_script(&mut self) {
        let Some(t0) = self.dev.loaded_at else { return };
        let elapsed = t0.elapsed().as_secs_f64();
        while self.dev.script.first().is_some_and(|(t, _)| *t <= elapsed) {
            let (_, step) = self.dev.script.remove(0);
            match step {
                DevStep::Act(a) => self.act(a),
                DevStep::Select(ids) => {
                    if let Some(open) = &self.open {
                        let p = open.doc.snapshot().clone();
                        self.timeline.selection.clear();
                        for id in ids {
                            self.timeline.selection.select_clip(
                                &p,
                                vodsmith_core::model::ClipId(id),
                                true,
                            );
                        }
                    }
                }
                DevStep::Key(key) => self.dev.mouse_frames.push_back((
                    vec![egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    egui::Modifiers::NONE,
                )),
                DevStep::EpisodePanel => self.episode.toggle(),
                DevStep::Export => {
                    if let Some(o) = &self.open {
                        self.export.open_dialog(
                            o.doc.snapshot(),
                            o.doc.paths(),
                            self.timeline.marks.range(),
                        );
                    }
                }
                DevStep::Playhead(secs) => {
                    let to = Ns((secs * 1e9) as i64);
                    self.timeline.playhead = to;
                    self.send(vec![Cmd::Seek {
                        to,
                        mode: vodsmith_engine::SeekMode::Accurate,
                    }]);
                }
            }
        }
        while self.dev.mouse.first().is_some_and(|(t, _)| *t <= elapsed) {
            let (_, m) = self.dev.mouse.remove(0);
            self.dev.mouse_frames.extend(m.frames());
        }
        if !self.dev.script.is_empty() || !self.dev.mouse.is_empty() {
            self.poll();
        }
    }

    /// Debug: requests due screenshots; the callback writes a PPM file.
    pub(super) fn dev_screenshots(&mut self, ctx: &egui::Context) {
        let (Some(dir), Some(t0)) = (self.dev.shot_dir.clone(), self.dev.loaded_at) else {
            return;
        };
        let elapsed = t0.elapsed().as_secs_f64();
        if self.dev.shots.first().is_some_and(|t| *t <= elapsed) {
            self.dev.shots.remove(0);
            self.dev.shot_n += 1;
            let path = dir.join(format!("shot{}.ppm", self.dev.shot_n));
            let cb = egui::ScreenshotCallback::new(move |img| {
                let mut out = format!("P6\n{} {}\n255\n", img.width(), img.height()).into_bytes();
                for p in &img.pixels {
                    out.extend_from_slice(&[p.r(), p.g(), p.b()]);
                }
                if let Err(e) = std::fs::write(&path, out) {
                    tracing::warn!("screenshot: {e}");
                }
            });
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(cb));
        }
        if !self.dev.shots.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    pub(super) fn inject_dev_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // Debug: inject the scripted pointer gestures, one group per frame.
        if let Some((events, mods)) = self.dev.mouse_frames.pop_front() {
            raw.events.extend(events);
            raw.events.insert(0, egui::Event::ModifiersChanged(mods));
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_mouse_parses() {
        let m = parse_mouse("9:drag=1,2,3,4:alt;5:click=7,8;6:rclick=1,1;bad");
        assert_eq!(m.len(), 3);
        assert_eq!(m[0].0, 5.0);
        assert!(matches!(m[2].1, DevMouse::Drag { alt: true, .. }));
    }

    #[test]
    fn dev_script_parses() {
        let s = parse_script("5:stop, 2:fwd,3:step=-1,4:sec=2,bad,1:x=1");
        assert_eq!(
            s,
            vec![
                (2.0, DevStep::Act(Action::ShuttleForward)),
                (3.0, DevStep::Act(Action::Step(-1))),
                (4.0, DevStep::Act(Action::Seconds(2))),
                (5.0, DevStep::Act(Action::Stop)),
            ]
        );
    }

    #[test]
    fn dev_script_parses_edits() {
        let s = parse_script("1:sel=10+11,2:at=2.5,3:split,4:undo,5:chapter");
        assert_eq!(
            s,
            vec![
                (1.0, DevStep::Select(vec![10, 11])),
                (2.0, DevStep::Playhead(2.5)),
                (3.0, DevStep::Act(Action::Edit(EditOp::Split))),
                (4.0, DevStep::Act(Action::Undo)),
                (5.0, DevStep::Act(Action::Edit(EditOp::AddChapter))),
            ]
        );
    }
}
