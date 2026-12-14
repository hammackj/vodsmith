//! Edit subcommands: each maps 1:1 onto an `EditCommand`.

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use vodsmith_core::edit::{Edge, EditCommand};
use vodsmith_core::model::{
    ClipContent, ClipId, CutId, MarkerId, MarkerKind, TitlePreset, TitleStyle, TrackId, TrackKind,
};
use vodsmith_core::time::Range;

use super::{Common, EdgeArg, WriteOpts, bad_request, execute, time_arg};

#[derive(Args)]
pub struct Opts {
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Subcommand)]
pub enum EditCmd {
    /// Split clips at a time (all clips under it, or those in --clip).
    Split {
        /// `1:02:03.5`, `90s` or `5400f`.
        time: String,
        #[arg(long, value_delimiter = ',')]
        clip: Option<Vec<ClipId>>,
        #[command(flatten)]
        o: Opts,
    },
    /// Ripple-delete a time range on every track.
    Cut {
        start: String,
        end: String,
        #[command(flatten)]
        o: Opts,
    },
    /// Accept suggested cuts (`s9`; `vodsmith cuts --status pending` lists
    /// them): ripple-deletes what they cover (one undo step).
    Accept {
        #[arg(required = true)]
        cuts: Vec<CutId>,
        #[command(flatten)]
        o: Opts,
    },
    /// Reject suggested cuts (`s9`): they are remembered and not suggested
    /// again.
    Reject {
        #[arg(required = true)]
        cuts: Vec<CutId>,
        #[command(flatten)]
        o: Opts,
    },
    /// Keep suggested cuts (`s9`) as the game's voice-over: nothing is cut,
    /// the Game track is boosted over them and the mic ducked under them
    /// (adding the boost and the duck if the tracks have none).
    VoiceOver {
        #[arg(required = true)]
        cuts: Vec<CutId>,
        #[command(flatten)]
        o: Opts,
    },
    /// Remove clips leaving a gap.
    Lift {
        #[arg(required = true)]
        clips: Vec<ClipId>,
        #[command(flatten)]
        o: Opts,
    },
    /// Trim a clip's `in` or `out` edge to a timeline time.
    Trim {
        clip: ClipId,
        edge: EdgeArg,
        time: String,
        #[arg(long)]
        ripple: bool,
        #[command(flatten)]
        o: Opts,
    },
    /// Move clips (and their linked clips) by a time delta.
    Move {
        #[arg(required = true)]
        clips: Vec<ClipId>,
        /// Delta, e.g. `2s` or `-30f` (write `--by=-30f`).
        #[arg(long, allow_hyphen_values = true)]
        by: String,
        /// Move onto this track.
        #[arg(long)]
        to_track: Option<TrackId>,
        #[command(flatten)]
        o: Opts,
    },
    /// Slide the source of a clip under its fixed timeline position.
    #[command(group(clap::ArgGroup::new("slip_delta").required(true).multiple(false).args(["delta", "by"])))]
    Slip {
        clip: ClipId,
        /// Delta, e.g. `2s` or `-30f`.
        // SignedTime lets `-2f` through but rejects `--flag` as an unexpected
        // argument, so a stray flag is never taken for the delta.
        #[arg(allow_hyphen_values = true, value_parser = SignedTime, value_name = "DELTA")]
        delta: Option<String>,
        /// The delta as an option, like `move --by` (write `--by=-30f`).
        #[arg(long = "by", allow_hyphen_values = true, value_parser = SignedTime, value_name = "DELTA")]
        by: Option<String>,
        #[command(flatten)]
        o: Opts,
    },
    /// Markers: add, rm, rename.
    #[command(subcommand)]
    Marker(MarkerCmd),
    /// Chapters (markers of kind chapter).
    #[command(subcommand)]
    Chapter(ChapterCmd),
    /// Titles: add, edit.
    #[command(subcommand)]
    Title(TitleCmd),
    /// Set the gain of a track (`t3`) or clip (`c12`): `0.5`, `1.5` or `-6db`.
    Volume {
        target: VolumeTarget,
        #[arg(allow_hyphen_values = true)]
        gain: String,
        #[command(flatten)]
        o: Opts,
    },
    /// Mute a track.
    Mute {
        track: TrackId,
        #[command(flatten)]
        o: Opts,
    },
    /// Unmute a track.
    Unmute {
        track: TrackId,
        #[command(flatten)]
        o: Opts,
    },
    /// Solo a track.
    Solo {
        track: TrackId,
        #[command(flatten)]
        o: Opts,
    },
    /// Clear solo on a track.
    Unsolo {
        track: TrackId,
        #[command(flatten)]
        o: Opts,
    },
}

#[derive(Subcommand)]
pub enum MarkerCmd {
    /// Add a note marker (or a thumbnail candidate with `--thumbnail`).
    Add {
        time: String,
        name: String,
        /// Mark this frame as a thumbnail candidate (`vodsmith thumbnails`).
        #[arg(long)]
        thumbnail: bool,
        #[command(flatten)]
        o: Opts,
    },
    /// Remove a marker.
    Rm {
        id: MarkerId,
        #[command(flatten)]
        o: Opts,
    },
    /// Rename a marker.
    Rename {
        id: MarkerId,
        name: String,
        #[command(flatten)]
        o: Opts,
    },
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum PresetArg {
    LowerThird,
    Center,
    Top,
    Caption,
}

impl From<PresetArg> for TitlePreset {
    fn from(p: PresetArg) -> TitlePreset {
        match p {
            PresetArg::LowerThird => TitlePreset::LowerThird,
            PresetArg::Center => TitlePreset::Center,
            PresetArg::Top => TitlePreset::Top,
            PresetArg::Caption => TitlePreset::Caption,
        }
    }
}

#[derive(Subcommand)]
pub enum TitleCmd {
    /// Add a text title on an overlay track from START to --end (or for
    /// --duration).
    #[command(group(clap::ArgGroup::new("when").required(true).multiple(false).args(["end", "duration"])))]
    Add {
        /// When it appears: `1:02:03.5`, `90s` or `5400f`.
        #[arg(allow_hyphen_values = true, value_parser = SignedTime)]
        start: String,
        /// The text (newlines make lines).
        text: String,
        /// When it disappears (exclusive); or give --duration.
        #[arg(long, allow_hyphen_values = true, value_parser = SignedTime)]
        end: Option<String>,
        /// How long it stays, e.g. `3s`.
        #[arg(long, allow_hyphen_values = true, value_parser = SignedTime)]
        duration: Option<String>,
        /// Overlay track (default: the first overlay track).
        #[arg(long)]
        track: Option<TrackId>,
        /// Placement (default lower_third).
        #[arg(long, value_enum)]
        style: Option<PresetArg>,
        /// Font size in pixels at 1080p, 8 to 400 (default 64).
        #[arg(long, allow_hyphen_values = true)]
        size: Option<i64>,
        #[command(flatten)]
        o: Opts,
    },
    /// Change a title's text, placement or size.
    Edit {
        clip: ClipId,
        #[arg(long)]
        text: Option<String>,
        #[arg(long, value_enum)]
        style: Option<PresetArg>,
        /// Font size in pixels at 1080p, 8 to 400.
        #[arg(long, allow_hyphen_values = true)]
        size: Option<i64>,
        #[command(flatten)]
        o: Opts,
    },
}

#[derive(Subcommand)]
pub enum ChapterCmd {
    /// Add a chapter marker.
    Add {
        time: String,
        name: String,
        #[command(flatten)]
        o: Opts,
    },
}

pub fn run(cmd: EditCmd, common: &Common) -> Result<()> {
    match cmd {
        EditCmd::Split { time, clip, o } => execute(common, &o.write, |s| {
            Ok(EditCommand::Split {
                at: time_arg(s, &time)?,
                clips: clip,
            })
        }),
        EditCmd::Cut { start, end, o } => execute(common, &o.write, |s| {
            Ok(EditCommand::RippleDelete {
                range: Range::new(time_arg(s, &start)?, time_arg(s, &end)?),
            })
        }),
        EditCmd::Accept { cuts, o } => execute(common, &o.write, |_| {
            Ok(EditCommand::AcceptCuts { ids: cuts })
        }),
        EditCmd::Reject { cuts, o } => execute(common, &o.write, |_| {
            Ok(EditCommand::RejectCuts { ids: cuts })
        }),
        EditCmd::VoiceOver { cuts, o } => execute(common, &o.write, |p| {
            Ok(crate::rough::keep_as_voice_over(p, cuts))
        }),
        EditCmd::Lift { clips, o } => {
            execute(common, &o.write, |_| Ok(EditCommand::Lift { ids: clips }))
        }
        EditCmd::Trim {
            clip,
            edge,
            time,
            ripple,
            o,
        } => execute(common, &o.write, |s| {
            Ok(EditCommand::Trim {
                clip,
                edge: match edge {
                    EdgeArg::In => Edge::In,
                    EdgeArg::Out => Edge::Out,
                },
                to: time_arg(s, &time)?,
                ripple,
            })
        }),
        EditCmd::Move {
            clips,
            by,
            to_track,
            o,
        } => execute(common, &o.write, |s| {
            Ok(EditCommand::MoveClips {
                ids: clips,
                delta: time_arg(s, &by)?,
                to_track,
            })
        }),
        EditCmd::Slip { clip, delta, by, o } => execute(common, &o.write, |s| {
            // clap requires exactly one of the two.
            let delta = delta.or(by).unwrap_or_default();
            Ok(EditCommand::Slip {
                clip,
                delta: time_arg(s, &delta)?,
            })
        }),
        EditCmd::Marker(m) => match m {
            MarkerCmd::Add {
                time,
                name,
                thumbnail,
                o,
            } => execute(common, &o.write, |s| {
                Ok(EditCommand::AddMarker {
                    at: time_arg(s, &time)?,
                    name,
                    kind: if thumbnail {
                        MarkerKind::Thumbnail
                    } else {
                        MarkerKind::Note
                    },
                })
            }),
            MarkerCmd::Rm { id, o } => {
                execute(common, &o.write, |_| Ok(EditCommand::DeleteMarker { id }))
            }
            MarkerCmd::Rename { id, name, o } => execute(common, &o.write, |_| {
                Ok(EditCommand::RenameMarker { id, name })
            }),
        },
        EditCmd::Chapter(ChapterCmd::Add { time, name, o }) => execute(common, &o.write, |s| {
            Ok(EditCommand::AddMarker {
                at: time_arg(s, &time)?,
                name,
                kind: MarkerKind::Chapter,
            })
        }),
        EditCmd::Title(TitleCmd::Add {
            start,
            text,
            end,
            duration,
            track,
            style,
            size,
            o,
        }) => execute(common, &o.write, |s| {
            let track = match track {
                Some(t) => t,
                None => s
                    .tracks
                    .iter()
                    .find(|t| t.kind == TrackKind::Overlay)
                    .map(|t| t.id)
                    .ok_or_else(|| anyhow::anyhow!("no overlay track; pass --track"))?,
            };
            let start = time_arg(s, &start)?;
            let end = match (end, duration) {
                (Some(e), None) => time_arg(s, &e)?,
                (None, Some(d)) => start + time_arg(s, &d)?,
                _ => anyhow::bail!("give exactly one of --end and --duration"),
            };
            let mut st = TitleStyle::default();
            if let Some(p) = style {
                st.preset = p.into();
            }
            if let Some(n) = size {
                st.size = title_size(n)?;
            }
            Ok(EditCommand::AddTitle {
                track,
                range: Range::new(start, end),
                text,
                style: st,
            })
        }),
        EditCmd::Title(TitleCmd::Edit {
            clip,
            text,
            style,
            size,
            o,
        }) => execute(common, &o.write, |s| {
            let style = if style.is_some() || size.is_some() {
                let mut st = match s.clip(clip).map(|c| &c.content) {
                    Some(ClipContent::Title { style, .. }) => *style,
                    _ => TitleStyle::default(),
                };
                if let Some(p) = style {
                    st.preset = p.into();
                }
                if let Some(n) = size {
                    st.size = title_size(n)?;
                }
                Some(st)
            } else {
                None
            };
            Ok(EditCommand::EditTitle { clip, text, style })
        }),
        EditCmd::Volume { target, gain, o } => execute(common, &o.write, |_| {
            let gain = vodsmith_api::parse_gain(&gain)?;
            Ok(match target {
                VolumeTarget::Track(id) => EditCommand::SetTrackMix {
                    id,
                    muted: None,
                    solo: None,
                    gain: Some(gain),
                },
                VolumeTarget::Clip(id) => EditCommand::SetClipAudio {
                    ids: vec![id],
                    gain: Some(gain),
                    fade_in: None,
                    fade_out: None,
                },
            })
        }),
        EditCmd::Mute { track, o } => mix(common, o, track, Some(true), None),
        EditCmd::Unmute { track, o } => mix(common, o, track, Some(false), None),
        EditCmd::Solo { track, o } => mix(common, o, track, None, Some(true)),
        EditCmd::Unsolo { track, o } => mix(common, o, track, None, Some(false)),
    }
}

fn mix(
    common: &Common,
    o: Opts,
    id: TrackId,
    muted: Option<bool>,
    solo: Option<bool>,
) -> Result<()> {
    execute(common, &o.write, |_| {
        Ok(EditCommand::SetTrackMix {
            id,
            muted,
            solo,
            gain: None,
        })
    })
}

/// `--size` is read signed so a negative value gets the range message.
fn title_size(n: i64) -> Result<u32> {
    match u32::try_from(n) {
        Ok(v) if (8..=400).contains(&v) => Ok(v),
        _ => Err(bad_request(format!(
            "title size {n} is out of range: it must be 8 to 400 pixels"
        ))),
    }
}

/// A time argument that may be negative (`-30f`, `-1s`): a leading `-` is
/// accepted only when a digit follows, so `--flags` still reach clap's
/// "unexpected argument" error (as a real clap error, not "invalid value").
#[derive(Clone)]
pub struct SignedTime;

impl clap::builder::TypedValueParser for SignedTime {
    type Value = String;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<String, clap::Error> {
        let s = value.to_string_lossy().into_owned();
        if let Some(rest) = s.strip_prefix('-')
            && !rest.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::UnknownArgument,
                format!("unexpected argument '{s}' found\n"),
            )
            .with_cmd(cmd));
        }
        Ok(s)
    }
}

/// What `volume` sets: a track (`t3`) or a clip (`c12`). Parsed by clap, so a
/// bad id is a usage error like it is for `mute`.
#[derive(Clone, Debug)]
pub enum VolumeTarget {
    Track(TrackId),
    Clip(ClipId),
}

impl std::str::FromStr for VolumeTarget {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let bad = || format!("{s:?} must be a track (t3) or clip (c12) id");
        if s.starts_with('t') {
            match s.parse::<TrackId>() {
                Ok(id) => return Ok(VolumeTarget::Track(id)),
                Err(e) if e.overflow => return Err(format!("volume target: {e}")),
                Err(_) => {}
            }
        }
        if s.starts_with('c') {
            match s.parse::<ClipId>() {
                Ok(id) => return Ok(VolumeTarget::Clip(id)),
                Err(e) if e.overflow => return Err(format!("volume target: {e}")),
                Err(_) => {}
            }
        }
        Err(bad())
    }
}
