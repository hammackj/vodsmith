//! Keyboard table for the transport and the pure transport state
//! machine that turns an [`Action`] into engine commands.
//!
//! Keys are ignored while a text field has focus and when Alt is held. Ctrl
//! only matches the bindings that list it (undo, duplicate, link).

use egui::Key;
use vodsmith_core::time::{FrameRate, Ns};
use vodsmith_engine::{Cmd, SeekMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    PlayPause,
    /// L: forward at 1x, then 2x, 4x, 8x on each press.
    ShuttleForward,
    /// J: the same in reverse.
    ShuttleReverse,
    /// K: pause and return to 1x.
    Stop,
    /// Frames, negative = back.
    Step(i32),
    /// Whole seconds, negative = back.
    Seconds(i32),
    /// Home / End: the first / last frame of the timeline.
    TimelineStart,
    TimelineEnd,
    /// Up / Down: the previous / next edit point (clip start or end).
    PrevEdit,
    NextEdit,
    /// Shift+Up / Shift+Down: the previous / next game log event.
    PrevEvent,
    NextEvent,
    /// A timeline edit.
    Edit(EditOp),
    /// In / Out marks (view state, not an edit).
    Mark(MarkOp),
    Undo,
    Redo,
    /// Timeline zoom: Ctrl+= / Ctrl+- / Ctrl+0 / Ctrl+Shift+0.
    Zoom(ZoomOp),
    /// Ctrl+W: close the episode and go to its series page.
    CloseEpisode,
    /// G or the camera button: save the frame at the playhead as a JPG.
    GrabFrame,
    /// E or the timeline's "Trim dead ends" button: cut the silence before
    /// the first word and after the last.
    TrimEnds,
    /// C or the timeline's "Cut" toggle: the razor tool.
    CutTool,
    /// Edit menu: the audio gain presets window.
    GainPresets,
    /// Opens the add-image-overlay window.
    AddOverlay,
    /// Edit menu: the series' outro at the end of the timeline.
    AppendOutro,
    /// Edit menu: the styled text window, for a new text.
    AddText,
    /// Edit menu: the styled text window for the selected text overlay.
    EditText,
    /// Edit menu: build or update the credit roll from a members export.
    CreditRoll,
    /// Edit menu: render the outro project and make it the series outro.
    RenderOutro,
}

/// Timeline zoom operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomOp {
    In,
    Out,
    /// The whole timeline.
    Fit,
    /// The selection, else the In/Out range.
    Selection,
}

impl ZoomOp {
    /// Menu text.
    pub fn label(self) -> &'static str {
        match self {
            ZoomOp::In => "Zoom in",
            ZoomOp::Out => "Zoom out",
            ZoomOp::Fit => "Zoom to fit",
            ZoomOp::Selection => "Zoom to selection",
        }
    }

    /// Shortcut hint for menus.
    pub fn shortcut(self) -> &'static str {
        match self {
            ZoomOp::In => "Ctrl+=",
            ZoomOp::Out => "Ctrl+-",
            ZoomOp::Fit => "Ctrl+0",
            ZoomOp::Selection => "Ctrl+Shift+0",
        }
    }
}

/// In / Out mark operations: I / O set, Alt+I / Alt+O clear, Alt+X clears
/// both, X marks a clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkOp {
    SetIn,
    SetOut,
    ClearIn,
    ClearOut,
    /// Alt+X: clears In and Out.
    ClearBoth,
    /// X: In and Out around the clip under the playhead.
    MarkClip,
}

impl MarkOp {
    /// The Edit menu's In / Out items, in menu order.
    pub const MENU: [MarkOp; 6] = [
        MarkOp::SetIn,
        MarkOp::SetOut,
        MarkOp::MarkClip,
        MarkOp::ClearIn,
        MarkOp::ClearOut,
        MarkOp::ClearBoth,
    ];

    pub fn label(self) -> &'static str {
        match self {
            MarkOp::SetIn => "Set In",
            MarkOp::SetOut => "Set Out",
            MarkOp::ClearIn => "Clear In",
            MarkOp::ClearOut => "Clear Out",
            MarkOp::ClearBoth => "Clear In and Out",
            MarkOp::MarkClip => "Mark clip",
        }
    }

    pub fn shortcut(self) -> &'static str {
        match self {
            MarkOp::SetIn => "I",
            MarkOp::SetOut => "O",
            MarkOp::ClearIn => "Alt+I",
            MarkOp::ClearOut => "Alt+O",
            MarkOp::ClearBoth => "Alt+X",
            MarkOp::MarkClip => "X",
        }
    }
}

/// Edit operations on the selection and playhead; `edit_ops::command_for`
/// turns each into one `EditCommand`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditOp {
    /// S: split selected clips (or every clip under the playhead).
    Split,
    /// Delete: remove the selected marker, else ripple delete the selection.
    Delete,
    /// Ripple delete of the selected clips or range (never a marker).
    RippleDelete,
    /// Shift+Delete: remove clips and leave a gap.
    Lift,
    Duplicate,
    Link,
    Unlink,
    /// Every linked clip of the project unlinked, one undo step.
    UnlinkAll,
    /// M / Shift+M.
    AddMarker,
    AddChapter,
    /// T: a title at the playhead on the first overlay track.
    AddTitle,
    /// Shift+D: the default transition at the cut nearest the playhead on
    /// the selected video track.
    AddTransition,
    /// Enter / A: accept the selected suggested cuts.
    AcceptCuts,
    /// R: reject them (Backspace / Delete do too, see `edit_ops`).
    RejectCuts,
    /// V: keep them as the game's voice-over (boosted, the mic ducked).
    KeepAsVoiceOver,
}

impl EditOp {
    /// Menu text.
    pub fn label(self) -> &'static str {
        match self {
            EditOp::Split => "Split at playhead",
            EditOp::Delete => "Delete",
            EditOp::RippleDelete => "Ripple delete",
            EditOp::Lift => "Delete, leave gap",
            EditOp::Duplicate => "Duplicate",
            EditOp::Link => "Link clips",
            EditOp::Unlink => "Unlink clips",
            EditOp::UnlinkAll => "Unlink all clips",
            EditOp::AddMarker => "Add marker",
            EditOp::AddChapter => "Add chapter",
            EditOp::AddTitle => "Add title at playhead",
            EditOp::AddTransition => "Add transition at playhead",
            EditOp::AcceptCuts => "Accept suggested cuts",
            EditOp::RejectCuts => "Reject suggested cuts",
            EditOp::KeepAsVoiceOver => "Keep suggested cuts as voice-over",
        }
    }

    /// Shortcut hint for menus.
    pub fn shortcut(self) -> &'static str {
        match self {
            EditOp::Split => "S",
            EditOp::Delete | EditOp::Lift => "Del",
            EditOp::RippleDelete => "Shift+Del",
            EditOp::Duplicate => "Ctrl+D",
            EditOp::Link => "Ctrl+L",
            EditOp::Unlink => "Ctrl+Shift+L",
            EditOp::UnlinkAll => "",
            EditOp::AddMarker => "M",
            EditOp::AddChapter => "Shift+M",
            EditOp::AddTitle => "T",
            EditOp::AddTransition => "Shift+D",
            EditOp::AcceptCuts => "Enter",
            EditOp::RejectCuts => "R",
            EditOp::KeepAsVoiceOver => "V",
        }
    }
}

/// `(key, ctrl, shift, action)`. K held turns J/L into frame steps; see
/// [`lookup`].
pub const BINDINGS: &[(Key, bool, bool, Action)] = &[
    (Key::Space, false, false, Action::PlayPause),
    (Key::L, false, false, Action::ShuttleForward),
    (Key::J, false, false, Action::ShuttleReverse),
    (Key::K, false, false, Action::Stop),
    (Key::ArrowLeft, false, false, Action::Step(-1)),
    (Key::ArrowRight, false, false, Action::Step(1)),
    (Key::ArrowLeft, false, true, Action::Seconds(-1)),
    (Key::ArrowRight, false, true, Action::Seconds(1)),
    (Key::Home, false, false, Action::TimelineStart),
    (Key::End, false, false, Action::TimelineEnd),
    (Key::ArrowUp, false, false, Action::PrevEdit),
    (Key::ArrowDown, false, false, Action::NextEdit),
    (Key::ArrowUp, false, true, Action::PrevEvent),
    (Key::ArrowDown, false, true, Action::NextEvent),
    (Key::S, false, false, Action::Edit(EditOp::Split)),
    (Key::Delete, false, false, Action::Edit(EditOp::Delete)),
    (Key::Backspace, false, false, Action::Edit(EditOp::Delete)),
    (Key::Delete, false, true, Action::Edit(EditOp::RippleDelete)),
    (
        Key::Backspace,
        false,
        true,
        Action::Edit(EditOp::RippleDelete),
    ),
    (Key::D, true, false, Action::Edit(EditOp::Duplicate)),
    (Key::L, true, false, Action::Edit(EditOp::Link)),
    (Key::L, true, true, Action::Edit(EditOp::Unlink)),
    (Key::M, false, false, Action::Edit(EditOp::AddMarker)),
    (Key::M, false, true, Action::Edit(EditOp::AddChapter)),
    (Key::T, false, false, Action::Edit(EditOp::AddTitle)),
    (Key::D, false, true, Action::Edit(EditOp::AddTransition)),
    (Key::Enter, false, false, Action::Edit(EditOp::AcceptCuts)),
    (Key::A, false, false, Action::Edit(EditOp::AcceptCuts)),
    (Key::R, false, false, Action::Edit(EditOp::RejectCuts)),
    (Key::V, false, false, Action::Edit(EditOp::KeepAsVoiceOver)),
    (Key::I, false, false, Action::Mark(MarkOp::SetIn)),
    (Key::O, false, false, Action::Mark(MarkOp::SetOut)),
    (Key::X, false, false, Action::Mark(MarkOp::MarkClip)),
    (Key::Z, true, false, Action::Undo),
    (Key::Z, true, true, Action::Redo),
    (Key::W, true, false, Action::CloseEpisode),
    (Key::G, false, false, Action::GrabFrame),
    (Key::E, false, false, Action::TrimEnds),
    (Key::C, false, false, Action::CutTool),
    (Key::Y, true, false, Action::Redo),
    // Ctrl++ is Ctrl+Shift+= on most layouts, so Shift is accepted too.
    (Key::Equals, true, false, Action::Zoom(ZoomOp::In)),
    (Key::Equals, true, true, Action::Zoom(ZoomOp::In)),
    (Key::Plus, true, false, Action::Zoom(ZoomOp::In)),
    (Key::Plus, true, true, Action::Zoom(ZoomOp::In)),
    (Key::Minus, true, false, Action::Zoom(ZoomOp::Out)),
    (Key::Num0, true, false, Action::Zoom(ZoomOp::Fit)),
    (Key::Num0, true, true, Action::Zoom(ZoomOp::Selection)),
];

/// Bindings that need Alt held (everything else is ignored with Alt down).
pub const ALT_BINDINGS: &[(Key, Action)] = &[
    (Key::I, Action::Mark(MarkOp::ClearIn)),
    (Key::O, Action::Mark(MarkOp::ClearOut)),
    (Key::X, Action::Mark(MarkOp::ClearBoth)),
];

/// The action for Alt+`key` (no Ctrl or Shift).
pub fn lookup_alt(key: Key) -> Option<Action> {
    ALT_BINDINGS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, a)| *a)
}

/// The action for a key press. `k_held`: K is currently down (K+J / K+L step
/// one frame back / forward).
pub fn lookup(key: Key, ctrl: bool, shift: bool, k_held: bool) -> Option<Action> {
    if k_held && !ctrl {
        match key {
            Key::J => return Some(Action::Step(-1)),
            Key::L => return Some(Action::Step(1)),
            _ => {}
        }
    }
    BINDINGS
        .iter()
        .find(|(k, c, s, _)| *k == key && *c == ctrl && *s == shift)
        .map(|(_, _, _, a)| *a)
}

/// Keys whose auto-repeat is wanted (holding an arrow keeps stepping).
pub fn repeats(key: Key) -> bool {
    matches!(key, Key::ArrowLeft | Key::ArrowRight)
}

/// Collects the transport actions for this frame from raw key events.
pub fn read_actions(ctx: &egui::Context) -> Vec<Action> {
    if ctx.egui_wants_keyboard_input() {
        return Vec::new();
    }
    ctx.input(|i| {
        let k_held = i.key_down(Key::K);
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } if !*repeat || repeats(*key) => {
                    if modifiers.alt {
                        (!modifiers.command && !modifiers.shift)
                            .then(|| lookup_alt(*key))
                            .flatten()
                    } else {
                        lookup(*key, modifiers.command, modifiers.shift, k_held)
                    }
                }
                _ => None,
            })
            .collect()
    })
}

/// The edit point to jump to from `pos`: the nearest one at least a frame
/// before (or after) it. `points` is sorted (`Project::edit_points`).
pub fn edit_point_target(points: &[Ns], pos: Ns, fps: FrameRate, forward: bool) -> Option<Ns> {
    let frame = fps.frame_to_ns(1).0;
    if forward {
        points.iter().copied().find(|p| p.0 >= pos.0 + frame)
    } else {
        points.iter().rev().copied().find(|p| p.0 <= pos.0 - frame)
    }
}

const SHUTTLE: [f64; 4] = [1.0, 2.0, 4.0, 8.0];

fn next_speed(current: f64) -> f64 {
    SHUTTLE
        .iter()
        .copied()
        .find(|s| *s > current + 1e-9)
        .unwrap_or(8.0)
}

/// What the UI believes the engine is doing (confirmed by engine events).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transport {
    pub playing: bool,
    /// Negative = reverse.
    pub rate: f64,
}

impl Default for Transport {
    fn default() -> Self {
        Transport {
            playing: false,
            rate: 1.0,
        }
    }
}

impl Transport {
    /// Applies `action` at timeline position `pos` and returns the engine
    /// commands to send.
    pub fn apply(&mut self, action: Action, pos: Ns, fps: FrameRate, duration: Ns) -> Vec<Cmd> {
        let mut out = Vec::new();
        match action {
            Action::PlayPause => {
                if self.playing {
                    self.playing = false;
                    out.push(Cmd::Pause);
                } else {
                    self.set_rate(1.0, &mut out);
                    self.playing = true;
                    out.push(Cmd::Play);
                }
            }
            Action::ShuttleForward => {
                let r = if self.playing && self.rate > 0.0 {
                    next_speed(self.rate)
                } else {
                    1.0
                };
                self.set_rate(r, &mut out);
                self.playing = true;
                out.push(Cmd::Play);
            }
            Action::ShuttleReverse => {
                // The engine wraps reverse play at 0 to the end; at the very
                // start there is nothing to play, so stay put and stopped.
                if pos <= Ns::ZERO {
                    if self.playing {
                        self.playing = false;
                        out.push(Cmd::Pause);
                    }
                    self.set_rate(1.0, &mut out);
                    return out;
                }
                let r = if self.playing && self.rate < 0.0 {
                    next_speed(-self.rate)
                } else {
                    1.0
                };
                self.set_rate(-r, &mut out);
                self.playing = true;
                out.push(Cmd::Play);
            }
            Action::Stop => {
                self.playing = false;
                out.push(Cmd::Pause);
                self.set_rate(1.0, &mut out);
            }
            Action::Step(n) => {
                self.playing = false;
                self.set_rate(1.0, &mut out);
                out.push(Cmd::Step(n));
            }
            Action::Seconds(n) => {
                let to = Ns((pos.0 + i64::from(n) * 1_000_000_000).clamp(0, duration.0.max(0)));
                out.push(Cmd::Seek {
                    to: fps.snap(to),
                    mode: SeekMode::Accurate,
                });
            }
            Action::TimelineStart => out.push(Cmd::Seek {
                to: Ns::ZERO,
                mode: SeekMode::Accurate,
            }),
            // The last frame, so the preview shows it.
            Action::TimelineEnd => out.push(Cmd::Seek {
                to: (fps.snap(duration) - fps.frame_to_ns(1)).max(Ns::ZERO),
                mode: SeekMode::Accurate,
            }),
            // Edits, marks, undo and edit-point jumps need the project: the
            // app handles them (see `edit_point_target`).
            Action::Edit(_)
            | Action::Mark(_)
            | Action::Undo
            | Action::Redo
            | Action::Zoom(_)
            | Action::CloseEpisode
            | Action::GrabFrame
            | Action::TrimEnds
            | Action::CutTool
            | Action::GainPresets
            | Action::AddOverlay
            | Action::AppendOutro
            | Action::AddText
            | Action::EditText
            | Action::CreditRoll
            | Action::RenderOutro
            | Action::PrevEdit
            | Action::NextEdit
            | Action::PrevEvent
            | Action::NextEvent => {}
        }
        out
    }

    fn set_rate(&mut self, rate: f64, out: &mut Vec<Cmd>) {
        if (self.rate - rate).abs() > 1e-9 {
            self.rate = rate;
            out.push(Cmd::SetRate(rate));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fps() -> FrameRate {
        FrameRate::new(30, 1)
    }
    const DUR: Ns = Ns(10_000_000_000);

    #[test]
    fn shift_up_down_jump_between_events() {
        assert_eq!(
            lookup(Key::ArrowUp, false, true, false),
            Some(Action::PrevEvent)
        );
        assert_eq!(
            lookup(Key::ArrowDown, false, true, false),
            Some(Action::NextEvent)
        );
        assert_eq!(
            lookup(Key::ArrowUp, false, false, false),
            Some(Action::PrevEdit)
        );
    }

    #[test]
    fn home_and_end_go_to_the_first_and_last_frame() {
        assert_eq!(
            lookup(Key::Home, false, false, false),
            Some(Action::TimelineStart)
        );
        assert_eq!(
            lookup(Key::End, false, false, false),
            Some(Action::TimelineEnd)
        );
        let mut t = Transport::default();
        let seek = |cmds: Vec<Cmd>| match cmds.as_slice() {
            [Cmd::Seek { to, .. }] => *to,
            other => panic!("{} commands, not one seek", other.len()),
        };
        let pos = Ns(5_000_000_000);
        assert_eq!(
            seek(t.apply(Action::TimelineStart, pos, fps(), DUR)),
            Ns::ZERO
        );
        assert_eq!(
            seek(t.apply(Action::TimelineEnd, pos, fps(), DUR)),
            fps().snap(DUR) - fps().frame_to_ns(1)
        );
    }

    #[test]
    fn edit_point_jumps() {
        let pts = [Ns(0), Ns(5_000_000_000), Ns(10_000_000_000)];
        let at = |s: i64, fwd| edit_point_target(&pts, Ns(s * 1_000_000_000), fps(), fwd);
        assert_eq!(at(0, true), Some(Ns(5_000_000_000)));
        assert_eq!(at(5, true), Some(Ns(10_000_000_000)));
        assert_eq!(at(5, false), Some(Ns(0)));
        assert_eq!(at(10, true), None);
        assert_eq!(at(0, false), None);
        // Just past a point still counts as past it.
        let p = Ns(5_000_000_000 + fps().frame_to_ns(1).0);
        assert_eq!(
            edit_point_target(&pts, p, fps(), false),
            Some(Ns(5_000_000_000))
        );
    }

    #[test]
    fn key_table() {
        assert_eq!(
            lookup(Key::Space, false, false, false),
            Some(Action::PlayPause)
        );
        assert_eq!(
            lookup(Key::L, false, false, false),
            Some(Action::ShuttleForward)
        );
        assert_eq!(
            lookup(Key::J, false, false, false),
            Some(Action::ShuttleReverse)
        );
        assert_eq!(lookup(Key::K, false, false, false), Some(Action::Stop));
        assert_eq!(
            lookup(Key::ArrowLeft, false, false, false),
            Some(Action::Step(-1))
        );
        assert_eq!(
            lookup(Key::ArrowRight, false, false, false),
            Some(Action::Step(1))
        );
        assert_eq!(
            lookup(Key::ArrowLeft, false, true, false),
            Some(Action::Seconds(-1))
        );
        assert_eq!(
            lookup(Key::ArrowRight, false, true, false),
            Some(Action::Seconds(1))
        );
        assert_eq!(lookup(Key::J, false, false, true), Some(Action::Step(-1)));
        assert_eq!(lookup(Key::L, false, false, true), Some(Action::Step(1)));
        assert_eq!(lookup(Key::Q, false, false, false), None);
    }

    #[test]
    fn edit_keys() {
        let edit = |k, c, s| lookup(k, c, s, false);
        assert_eq!(
            edit(Key::S, false, false),
            Some(Action::Edit(EditOp::Split))
        );
        assert_eq!(
            edit(Key::Delete, false, false),
            Some(Action::Edit(EditOp::Delete))
        );
        assert_eq!(
            edit(Key::Backspace, false, false),
            Some(Action::Edit(EditOp::Delete))
        );
        assert_eq!(
            edit(Key::Delete, false, true),
            Some(Action::Edit(EditOp::RippleDelete))
        );
        assert_eq!(
            edit(Key::D, true, false),
            Some(Action::Edit(EditOp::Duplicate))
        );
        assert_eq!(edit(Key::L, true, false), Some(Action::Edit(EditOp::Link)));
        assert_eq!(edit(Key::L, true, true), Some(Action::Edit(EditOp::Unlink)));
        assert_eq!(
            edit(Key::M, false, false),
            Some(Action::Edit(EditOp::AddMarker))
        );
        assert_eq!(
            edit(Key::M, false, true),
            Some(Action::Edit(EditOp::AddChapter))
        );
        assert_eq!(edit(Key::Z, true, false), Some(Action::Undo));
        assert_eq!(edit(Key::Z, true, true), Some(Action::Redo));
        assert_eq!(edit(Key::Y, true, false), Some(Action::Redo));
        // G grabs the frame at the playhead; Ctrl+G is not bound.
        assert_eq!(edit(Key::G, false, false), Some(Action::GrabFrame));
        assert_eq!(edit(Key::G, true, false), None);
        // E trims the dead ends.
        assert_eq!(edit(Key::E, false, false), Some(Action::TrimEnds));
        assert_eq!(edit(Key::C, false, false), Some(Action::CutTool));
        assert_eq!(
            edit(Key::C, true, false),
            None,
            "Ctrl+C is not the cut tool"
        );
        assert_eq!(edit(Key::E, true, false), None);
        // Plain D, and Ctrl+S, are not bound.
        assert_eq!(edit(Key::D, false, false), None);
        assert_eq!(
            lookup(Key::D, false, true, false),
            Some(Action::Edit(EditOp::AddTransition)),
            "Shift+D adds a transition"
        );
        assert_eq!(edit(Key::S, true, false), None);
    }

    #[test]
    fn zoom_keys() {
        let z = |k, shift| lookup(k, true, shift, false);
        assert_eq!(z(Key::Equals, false), Some(Action::Zoom(ZoomOp::In)));
        assert_eq!(z(Key::Plus, false), Some(Action::Zoom(ZoomOp::In)));
        assert_eq!(z(Key::Plus, true), Some(Action::Zoom(ZoomOp::In)));
        assert_eq!(z(Key::Minus, false), Some(Action::Zoom(ZoomOp::Out)));
        assert_eq!(z(Key::Num0, false), Some(Action::Zoom(ZoomOp::Fit)));
        assert_eq!(z(Key::Num0, true), Some(Action::Zoom(ZoomOp::Selection)));
        // Not without Ctrl, and not with Alt (Alt bindings are separate).
        for k in [Key::Equals, Key::Minus, Key::Num0] {
            assert_eq!(lookup(k, false, false, false), None);
            assert_eq!(lookup_alt(k), None);
        }
        // No zoom key shadows an existing binding: every other binding that
        // uses Ctrl is on a letter.
        for (k, c, _, a) in BINDINGS {
            if *c && !matches!(a, Action::Zoom(_)) {
                assert!(k.name().len() == 1 && k.name().chars().all(char::is_alphabetic));
            }
        }
        // Menu hints agree with the table.
        assert_eq!(ZoomOp::In.shortcut(), "Ctrl+=");
        assert_eq!(ZoomOp::Selection.shortcut(), "Ctrl+Shift+0");
    }

    #[test]
    fn zoom_is_not_a_transport_action() {
        let mut t = Transport::default();
        assert!(
            t.apply(Action::Zoom(ZoomOp::In), Ns::ZERO, fps(), DUR)
                .is_empty()
        );
    }

    #[test]
    fn no_duplicate_bindings() {
        for (i, a) in BINDINGS.iter().enumerate() {
            for b in &BINDINGS[i + 1..] {
                assert!(
                    (a.0, a.1, a.2) != (b.0, b.1, b.2),
                    "{:?} is bound twice",
                    (a.0, a.1, a.2)
                );
            }
        }
    }

    #[test]
    fn l_ramps_1_2_4_8_then_holds() {
        let mut t = Transport::default();
        let mut rates = Vec::new();
        for _ in 0..5 {
            t.apply(Action::ShuttleForward, Ns::ZERO, fps(), DUR);
            rates.push(t.rate);
        }
        assert_eq!(rates, [1.0, 2.0, 4.0, 8.0, 8.0]);
        assert!(t.playing);
    }

    #[test]
    fn j_ramps_in_reverse_and_l_resets_to_forward() {
        let mut t = Transport::default();
        t.apply(Action::ShuttleReverse, Ns(5_000_000_000), fps(), DUR);
        t.apply(Action::ShuttleReverse, Ns(5_000_000_000), fps(), DUR);
        assert_eq!(t.rate, -2.0);
        let cmds = t.apply(Action::ShuttleForward, Ns::ZERO, fps(), DUR);
        assert_eq!(t.rate, 1.0);
        assert!(matches!(cmds[0], Cmd::SetRate(r) if r == 1.0));
    }

    #[test]
    fn k_stops_and_resets_rate() {
        let mut t = Transport::default();
        t.apply(Action::ShuttleForward, Ns::ZERO, fps(), DUR);
        t.apply(Action::ShuttleForward, Ns::ZERO, fps(), DUR);
        let cmds = t.apply(Action::Stop, Ns::ZERO, fps(), DUR);
        assert!(!t.playing);
        assert_eq!(t.rate, 1.0);
        assert!(matches!(cmds[0], Cmd::Pause));
        assert!(matches!(cmds[1], Cmd::SetRate(r) if r == 1.0));
    }

    #[test]
    fn mark_keys() {
        let k = |key, c, s| lookup(key, c, s, false);
        assert_eq!(k(Key::I, false, false), Some(Action::Mark(MarkOp::SetIn)));
        assert_eq!(k(Key::O, false, false), Some(Action::Mark(MarkOp::SetOut)));
        assert_eq!(
            k(Key::X, false, false),
            Some(Action::Mark(MarkOp::MarkClip))
        );
        assert_eq!(k(Key::I, true, false), None);
        assert_eq!(lookup_alt(Key::I), Some(Action::Mark(MarkOp::ClearIn)));
        assert_eq!(lookup_alt(Key::O), Some(Action::Mark(MarkOp::ClearOut)));
        assert_eq!(lookup_alt(Key::X), Some(Action::Mark(MarkOp::ClearBoth)));
        assert_eq!(lookup_alt(Key::M), None);
    }

    #[test]
    fn reverse_at_zero_stays_stopped() {
        let mut t = Transport::default();
        let c = t.apply(Action::ShuttleReverse, Ns::ZERO, fps(), DUR);
        assert!(c.is_empty() && !t.playing && t.rate == 1.0);
        t.apply(Action::ShuttleReverse, Ns(1_000_000_000), fps(), DUR);
        assert!(t.playing && t.rate == -1.0);
        let c = t.apply(Action::ShuttleReverse, Ns::ZERO, fps(), DUR);
        assert!(!t.playing && t.rate == 1.0);
        assert!(c.iter().all(|c| !matches!(c, Cmd::Play)));
        assert!(matches!(c[0], Cmd::Pause));
    }

    #[test]
    fn forward_at_end_still_plays() {
        let mut t = Transport::default();
        let c = t.apply(Action::ShuttleForward, DUR, fps(), DUR);
        assert!(t.playing && matches!(c.last(), Some(Cmd::Play)));
    }

    #[test]
    fn space_toggles() {
        let mut t = Transport::default();
        let c = t.apply(Action::PlayPause, Ns::ZERO, fps(), DUR);
        assert!(t.playing && matches!(c.as_slice(), [Cmd::Play]));
        let c = t.apply(Action::PlayPause, Ns::ZERO, fps(), DUR);
        assert!(!t.playing && matches!(c.as_slice(), [Cmd::Pause]));
    }

    #[test]
    fn step_pauses_and_seconds_clamp() {
        let mut t = Transport::default();
        t.apply(Action::ShuttleForward, Ns::ZERO, fps(), DUR);
        let c = t.apply(Action::Step(-1), Ns::ZERO, fps(), DUR);
        assert!(!t.playing && matches!(c.as_slice(), [Cmd::Step(-1)]));
        let c = t.apply(Action::Seconds(-1), Ns(500_000_000), fps(), DUR);
        assert!(matches!(c.as_slice(), [Cmd::Seek { to, .. }] if *to == Ns::ZERO));
        let c = t.apply(Action::Seconds(1), Ns(9_900_000_000), fps(), DUR);
        assert!(matches!(c.as_slice(), [Cmd::Seek { to, .. }] if *to == DUR));
    }
}
