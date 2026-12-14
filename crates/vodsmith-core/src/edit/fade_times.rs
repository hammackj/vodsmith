//! Fade timing shared by `SetClipFades` and `SetClipAudio`.
//!
//! Both commands set a clip's fades by the same rules: the asked values are
//! snapped to whole frames, a value that is not asked for stays as it is, and
//! fades that would not fit the clip are clamped. The value being set gives
//! way to the one that stays; when both are set `fade_in` is placed first.
//! A clamp is reported with a note. Everything else (gain, which tracks are
//! allowed, the "already as asked" errors) stays with each command.

use crate::model::ClipId;
use crate::time::{FrameRate, Ns};

/// The fades a clip ends up with, and whether either asked value was cut
/// short to fit the clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FadeTimes {
    pub fade_in: Ns,
    pub fade_out: Ns,
    pub clamped: bool,
}

impl FadeTimes {
    /// The note for clip `id` when the fades were clamped, naming the fades
    /// it got instead.
    pub fn clamp_note(&self, id: ClipId) -> Option<String> {
        self.clamped.then(|| {
            format!(
                "{id}: fades clamped to fit the clip (in {}, out {})",
                self.fade_in.to_clock(),
                self.fade_out.to_clock()
            )
        })
    }
}

/// Works out the fades of a clip of `duration` that has `current` fades
/// (in, out) when `fade_in` and/or `fade_out` are asked for, at `fps`.
pub(super) fn fit_fades(
    fps: FrameRate,
    duration: Ns,
    current: (Ns, Ns),
    fade_in: Option<Ns>,
    fade_out: Option<Ns>,
) -> FadeTimes {
    let snap = |t: Ns| fps.frame_to_ns(fps.ns_to_frame_round(t));
    let (mut fi, mut fo) = current;
    match (fade_in, fade_out) {
        (Some(a), Some(b)) => {
            fi = snap(a).min(duration);
            fo = snap(b).min(duration - fi);
        }
        (Some(a), None) => fi = snap(a).min(duration - fo),
        (None, Some(b)) => fo = snap(b).min(duration - fi),
        (None, None) => {}
    }
    let clamped = fade_in.is_some_and(|a| snap(a) != fi) || fade_out.is_some_and(|b| snap(b) != fo);
    FadeTimes {
        fade_in: fi,
        fade_out: fo,
        clamped,
    }
}

#[cfg(test)]
mod tests {
    use crate::edit::{EditCommand, EditError, Executor};
    use crate::model::{Author, Clip, ClipId, Project};
    use crate::testutil::*;
    use crate::time::{FrameRate, Ns};

    /// One row of the table both commands run.
    struct Case {
        name: &'static str,
        fps: FrameRate,
        duration: Ns,
        /// The clip's fades (in, out) before the command.
        before: (Ns, Ns),
        fade_in: Option<Ns>,
        fade_out: Option<Ns>,
        /// The fades after the command and its notes, or `None` when the
        /// command has nothing to do.
        expect: Option<((Ns, Ns), &'static [&'static str])>,
    }

    const FPS60: FrameRate = FrameRate::new(60, 1);
    const ZERO: Ns = Ns::ZERO;

    fn f60(n: i64) -> Ns {
        FPS60.frame_to_ns(n)
    }

    fn cases() -> Vec<Case> {
        let row = |name, before, fade_in, fade_out, expect| Case {
            name,
            fps: FPS,
            duration: secs(10),
            before,
            fade_in,
            fade_out,
            expect,
        };
        vec![
            row(
                "fade in alone",
                (ZERO, ZERO),
                Some(secs(1)),
                None,
                Some(((secs(1), ZERO), &[])),
            ),
            row(
                "fade out alone keeps the fade in",
                (secs(2), ZERO),
                None,
                Some(secs(3)),
                Some(((secs(2), secs(3)), &[])),
            ),
            row(
                "fade in alone keeps the fade out",
                (ZERO, secs(4)),
                Some(secs(1)),
                None,
                Some(((secs(1), secs(4)), &[])),
            ),
            row(
                "a fade can be cleared",
                (secs(1), secs(2)),
                None,
                Some(ZERO),
                Some(((secs(1), ZERO), &[])),
            ),
            row(
                "a new fade in gives way to the fade out",
                (ZERO, secs(4)),
                Some(secs(9)),
                None,
                Some((
                    (secs(6), secs(4)),
                    &["c10: fades clamped to fit the clip (in 0:00:06.000, out 0:00:04.000)"],
                )),
            ),
            row(
                "a new fade out gives way to the fade in",
                (secs(4), ZERO),
                None,
                Some(secs(9)),
                Some((
                    (secs(4), secs(6)),
                    &["c10: fades clamped to fit the clip (in 0:00:04.000, out 0:00:06.000)"],
                )),
            ),
            row(
                "a fade longer than the clip is cut to the clip",
                (ZERO, ZERO),
                Some(secs(50)),
                None,
                Some((
                    (secs(10), ZERO),
                    &["c10: fades clamped to fit the clip (in 0:00:10.000, out 0:00:00.000)"],
                )),
            ),
            row(
                "both fades over the duration place the fade in first",
                (ZERO, ZERO),
                Some(secs(8)),
                Some(secs(8)),
                Some((
                    (secs(8), secs(2)),
                    &["c10: fades clamped to fit the clip (in 0:00:08.000, out 0:00:02.000)"],
                )),
            ),
            row(
                "both set, the fade in alone longer than the clip",
                (secs(1), secs(1)),
                Some(secs(12)),
                Some(secs(3)),
                Some((
                    (secs(10), ZERO),
                    &["c10: fades clamped to fit the clip (in 0:00:10.000, out 0:00:00.000)"],
                )),
            ),
            row(
                "both set and fitting replace both",
                (secs(1), secs(1)),
                Some(secs(2)),
                Some(secs(3)),
                Some(((secs(2), secs(3)), &[])),
            ),
            row(
                "a sub-frame value snaps to the nearest frame",
                (ZERO, ZERO),
                Some(Ns(101_000_000)),
                None,
                Some(((frames(3), ZERO), &[])),
            ),
            row(
                "a sub-frame fade out snaps before it is clamped",
                (secs(9), ZERO),
                None,
                Some(Ns(1_010_000_000)),
                Some(((secs(9), secs(1)), &[])),
            ),
            row(
                "a sub-frame value that rounds past the room left is clamped",
                (ZERO, secs(9)),
                Some(Ns(1_020_000_000)),
                None,
                Some((
                    (secs(1), secs(9)),
                    &["c10: fades clamped to fit the clip (in 0:00:01.000, out 0:00:09.000)"],
                )),
            ),
            // At 60 fps one frame rounds up to 16_666_667 ns and two frames
            // to 33_333_333 ns, so the fade out loses a nanosecond to fit
            // and that counts as a clamp.
            Case {
                name: "two frames filling a two-frame clip at 60 fps",
                fps: FPS60,
                duration: f60(2),
                ..row(
                    "",
                    (ZERO, ZERO),
                    Some(f60(1)),
                    Some(f60(1)),
                    Some((
                        (f60(1), f60(2) - f60(1)),
                        &["c10: fades clamped to fit the clip (in 0:00:00.016, out 0:00:00.016)"],
                    )),
                )
            },
            row(
                "asking for the current fade is nothing to do",
                (secs(1), ZERO),
                Some(secs(1)),
                None,
                None,
            ),
            row(
                "a value that snaps to the current fade is nothing to do",
                (frames(3), ZERO),
                Some(Ns(101_000_000)),
                None,
                None,
            ),
            row(
                "a clamp that lands on the current fade is nothing to do",
                (secs(6), secs(4)),
                Some(secs(9)),
                None,
                None,
            ),
        ]
    }

    /// A project holding clip `c10` on `track`, set up as the case asks.
    fn project(case: &Case, track: crate::model::TrackId) -> Project {
        let mut p = project_with_assets();
        p.settings.fps = case.fps;
        insert(
            &mut p,
            vec![Clip {
                fade_in: case.before.0,
                fade_out: case.before.1,
                ..clip(10, track, ZERO, case.duration)
            }],
        );
        p
    }

    /// Runs every case through one command, built by `command` from the asked
    /// fades, on a clip on `track`.
    fn run_table(
        track: crate::model::TrackId,
        command: impl Fn(Option<Ns>, Option<Ns>) -> EditCommand,
    ) {
        for case in cases() {
            let p = project(&case, track);
            let cmd = command(case.fade_in, case.fade_out);
            let mut work = p.clone();
            match case.expect {
                Some((fades, notes)) => {
                    let applied = Executor::execute(&mut work, cmd.clone(), Author::User)
                        .unwrap_or_else(|e| panic!("{}: {e:?}", case.name));
                    let c = work.clip(ClipId(10)).unwrap();
                    assert_eq!((c.fade_in, c.fade_out), fades, "{}", case.name);
                    assert_eq!(applied.notes, notes, "{}", case.name);
                    // Undo puts the old fades back.
                    let after = assert_round_trip(&p, cmd);
                    let c = after.clip(ClipId(10)).unwrap();
                    assert_eq!((c.fade_in, c.fade_out), fades, "{}", case.name);
                }
                None => {
                    let result = cmd.apply(&mut work);
                    assert!(
                        matches!(result, Err(EditError::Nothing(_))),
                        "{}: {result:?}",
                        case.name
                    );
                    assert_eq!(work, p, "{}", case.name);
                }
            }
        }
    }

    #[test]
    fn set_clip_fades_follows_the_table() {
        run_table(V1, |fade_in, fade_out| EditCommand::SetClipFades {
            clips: vec![ClipId(10)],
            fade_in,
            fade_out,
        });
    }

    #[test]
    fn set_clip_audio_follows_the_table() {
        run_table(A1, |fade_in, fade_out| EditCommand::SetClipAudio {
            ids: vec![ClipId(10)],
            gain: None,
            fade_in,
            fade_out,
        });
    }
}
