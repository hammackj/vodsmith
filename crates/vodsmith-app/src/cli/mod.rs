//! The `vodsmith` command line. Two modes (decision Q13): if a running app has
//! the project open, edits, undo/redo, `status`, `timeline` and the read
//! subcommands go through its HTTP API (`live`); otherwise the command opens
//! the project file through a `ProjectSession` itself.

/// Prints that exit quietly on a closed pipe instead of panicking (`vodsmith
/// timeline | head`). Defined before the submodules so every `println!` and
/// `print!` in `cli` goes through [`stdout::write`].
macro_rules! println {
    () => { $crate::cli::stdout::write(format_args!("\n")) };
    ($($t:tt)*) => { $crate::cli::stdout::write(format_args!("{}\n", format_args!($($t)*))) };
}
macro_rules! print {
    ($($t:tt)*) => { $crate::cli::stdout::write(format_args!($($t)*)) };
}

pub(crate) mod stdout {
    use std::io::{ErrorKind, Write};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    static BROKEN_PIPE: AtomicBool = AtomicBool::new(false);
    static WRITE_ERROR: Mutex<Option<String>> = Mutex::new(None);

    /// Writes to stdout. A closed pipe or another write error is remembered
    /// (later output is dropped) and the command winds down normally, so its
    /// session is dropped and releases the project lock; `main` then asks
    /// [`failure`] for the exit status.
    pub fn write(args: std::fmt::Arguments) {
        if BROKEN_PIPE.load(Ordering::Relaxed) || has_error() {
            return;
        }
        let mut out = std::io::stdout().lock();
        if let Err(e) = out.write_fmt(args) {
            if e.kind() == ErrorKind::BrokenPipe {
                BROKEN_PIPE.store(true, Ordering::Relaxed);
            } else if let Ok(mut slot) = WRITE_ERROR.lock() {
                *slot = Some(format!("cannot write to stdout: {e}"));
            }
        }
    }

    fn has_error() -> bool {
        WRITE_ERROR.lock().is_ok_and(|s| s.is_some())
    }

    /// Whether the reader closed the pipe (the output is simply cut short).
    pub fn broken_pipe() -> bool {
        BROKEN_PIPE.load(Ordering::Relaxed)
    }

    /// A stdout write error other than a closed pipe.
    pub fn failure() -> Option<String> {
        WRITE_ERROR.lock().ok().and_then(|s| s.clone())
    }
}

mod add;
mod add_streams;
mod edit;
mod effect;
mod episode;
mod export_text;
mod gain;
mod jlcut;
mod jobs;
mod library;
mod live;
#[cfg(feature = "eq-logs")]
mod logs;
mod mcp;
mod models;
#[cfg(feature = "nox")]
mod nox;
pub mod output;
mod outro;
mod overlay;
pub(crate) mod project;
mod proxies;
mod punch;
mod queue;
mod read;
mod relink;
mod render;
mod roles;
pub(crate) mod roughcut;
mod series;
mod settings;
mod short;
mod sounds;
mod speed;
mod thumbnail;
mod thumbnails;
mod transcribe;
mod transitions;
mod trim_ends;
mod update;
mod voiceover;
mod youtube;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};

use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, MarkerKind, Project, ProjectSettings};
use vodsmith_core::session::{Outcome, ProjectSession};
use vodsmith_core::time::{FrameRate, Ns, Range, parse_time};

use output::*;
use vodsmith_api::ProjectView;

/// The error and its causes on one line, leaving out a cause the message
/// above it already contains (`io x: No such file` + `No such file`).
pub fn error_message(e: &anyhow::Error) -> String {
    let mut out = String::new();
    for cause in e.chain() {
        let text = cause.to_string();
        if out.contains(&text) {
            continue;
        }
        if !out.is_empty() {
            out.push_str(": ");
        }
        out.push_str(&text);
    }
    out
}

/// An error that carries an API-style error code (for `--json` output).
#[derive(Debug)]
pub struct CodedError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for CodedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodedError {}

impl CodedError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        CodedError {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

/// The machine-readable `--json` error code for `e`, matching the API's codes
/// where there is one: `revision_mismatch`, `not_found`, `lock_held`,
/// `bad_request` (the API's name for a bad argument), `nothing_to_do`,
/// `edit_rejected`, `already_exists`, `invalid_project`, `io`; `error` when
/// nothing more specific is known.
pub fn error_code(e: &anyhow::Error) -> String {
    use vodsmith_core::edit::EditError;
    use vodsmith_core::lock::LockError;
    use vodsmith_core::session::SessionError;

    fn edit(e: &EditError) -> &'static str {
        match e {
            EditError::RevisionMismatch { .. } => "revision_mismatch",
            EditError::UnknownAsset(_)
            | EditError::UnknownTrack(_)
            | EditError::UnknownClip(_)
            | EditError::UnknownCut(_)
            | EditError::UnknownMarker(_)
            | EditError::UnknownLog(_) => "not_found",
            EditError::InvalidArgument(_)
            | EditError::Invalid(_)
            | EditError::NotAudioClip(_)
            | EditError::NotAudioTrack { .. } => "bad_request",
            EditError::NothingToDo | EditError::Nothing(_) => "nothing_to_do",
            _ => "edit_rejected",
        }
    }
    fn session_io(e: &vodsmith_core::io::IoError) -> Option<&'static str> {
        use vodsmith_core::io::IoError;
        Some(match e {
            IoError::AlreadyExists(_) => "already_exists",
            IoError::Io { .. } => "io",
            _ => "invalid_project",
        })
    }
    fn session(e: &SessionError) -> Option<&'static str> {
        match e {
            SessionError::Edit(e) => Some(edit(e)),
            SessionError::Stack(_) => Some("edit_rejected"),
            SessionError::Lock(LockError::Held { .. }) => Some("lock_held"),
            SessionError::Io(e) => session_io(e),
            SessionError::Lock(LockError::Io { .. }) => Some("io"),
            _ => None,
        }
    }
    fn media(e: &vodsmith_media::error::MediaError) -> Option<&'static str> {
        use vodsmith_media::error::MediaError as M;
        match e {
            M::UnknownModel(_) | M::Probe { .. } | M::Invalid(_) => Some("bad_request"),
            M::Io { .. } => Some("io"),
            M::Cancelled => Some("cancelled"),
            _ => None,
        }
    }
    for cause in e.chain() {
        if let Some(c) = cause.downcast_ref::<CodedError>() {
            return c.code.clone();
        }
        let code = if let Some(e) = cause.downcast_ref::<EditError>() {
            Some(edit(e))
        } else if let Some(e) = cause.downcast_ref::<SessionError>() {
            session(e)
        } else if let Some(vodsmith_media::ingest::IngestError::Session(s)) =
            cause.downcast_ref::<vodsmith_media::ingest::IngestError>()
        {
            session(s)
        } else if let Some(LockError::Held { .. }) = cause.downcast_ref::<LockError>() {
            Some("lock_held")
        } else if let Some(e) = cause.downcast_ref::<vodsmith_core::io::IoError>() {
            session_io(e)
        } else if let Some(e) = cause.downcast_ref::<vodsmith_api::ApiError>() {
            match e {
                vodsmith_api::ApiError::BadRequest(_) => Some("bad_request"),
                vodsmith_api::ApiError::NotFound(_) => Some("not_found"),
                _ => None,
            }
        } else if let Some(e) = cause.downcast_ref::<vodsmith_media::ingest::IngestError>() {
            use vodsmith_media::ingest::IngestError as I;
            match e {
                I::TooManyRoles { .. }
                | I::TooFewRoles { .. }
                | I::UnknownAsset(_)
                | I::NothingMissing(_)
                | I::NothingToPlace(_)
                | I::TooShort(_) => Some("bad_request"),
                I::Media(m) => media(m),
                I::Session(_) => None,
            }
        } else if let Some(e) = cause.downcast_ref::<vodsmith_media::error::MediaError>() {
            media(e)
        } else if cause
            .downcast_ref::<vodsmith_core::model::IdParseError>()
            .is_some()
            || cause
                .downcast_ref::<vodsmith_core::time::TimeParseError>()
                .is_some()
        {
            Some("bad_request")
        } else if cause.downcast_ref::<std::io::Error>().is_some() {
            Some("io")
        } else {
            None
        };
        if let Some(code) = code {
            return code.to_string();
        }
    }
    "error".to_string()
}

#[derive(Parser)]
#[command(name = "vodsmith", version, about = "VODsmith video editor and CLI")]
pub struct Cli {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Options every project command takes.
#[derive(Args, Clone)]
pub struct Common {
    /// Project directory (or its project file); default: search upward from
    /// the current directory.
    #[arg(short, long, global = true)]
    pub project: Option<PathBuf>,
    /// Machine-readable output.
    #[arg(long, global = true)]
    pub json: bool,
}

/// Extra options for commands that change the project.
#[derive(Args, Clone)]
pub struct WriteOpts {
    /// Record the change as made by the agent instead of the user.
    #[arg(long)]
    pub agent: bool,
    /// Fail unless the project is at this revision.
    #[arg(long, value_parser = parse_revision, allow_hyphen_values = true)]
    pub expected_revision: Option<u64>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Create a new project in a directory.
    New {
        dir: PathBuf,
        /// Frame rate, 1 to 240: `60`, `30000/1001` or `59.94`.
        /// Default 60; giving it (or `--size`) stops the first recording
        /// added from setting the fps and size.
        #[arg(long, value_parser = parse_fps, allow_hyphen_values = true)]
        fps: Option<FrameRate>,
        /// Resolution, e.g. `2560x1440` (the default).
        #[arg(long, value_parser = parse_size, allow_hyphen_values = true)]
        size: Option<(u32, u32)>,
    },
    /// Show or change the project's frame rate and size (the fps only while
    /// the timeline is empty).
    Settings(settings::SettingsArgs),
    /// Show or change the project's series, episode number and subtitle.
    Episode(episode::EpisodeArgs),
    /// The series library: list, add, edit series.
    #[command(subcommand)]
    Series(series::SeriesCmd),
    /// Sounds to find in the recordings, like the level-up ding: learn one
    /// from the timeline, then they show on the Keywords lane and the rough
    /// cut keeps them out of its dead-air cuts.
    #[command(subcommand)]
    Sounds(sounds::SoundsCmd),
    /// The series' member credit-roll outro: make its project, refresh the
    /// roll from YouTube's members export, render it as the series outro.
    #[command(subcommand)]
    Outro(outro::OutroCmd),
    /// The render queue: queue projects with `vodsmith render`'s options,
    /// list them, and render them one after another (`queue run`).
    #[command(subcommand)]
    Queue(queue::QueueCmd),
    /// Show or set the folder that holds the series library.
    Library(library::LibraryArgs),
    /// The videos' cards on a Nox board (the `nox` feature).
    #[cfg(feature = "nox")]
    #[command(subcommand)]
    Nox(nox::NoxCmd),
    /// Upload rendered episodes to YouTube: sign in once per channel
    /// (`connect`), then `upload -p DIR`; `quota` shows how many uploads are
    /// left today, `channels` lists the channels.
    Youtube(youtube::YoutubeArgs),
    /// Offline media: which recordings are online, and the folders searched
    /// for moved ones.
    #[command(subcommand)]
    Media(relink::MediaCmd),
    /// Point offline recordings at the files they moved to (checked by
    /// content key; one undo step).
    Relink(relink::RelinkArgs),
    /// Show path, revision, duration, tracks, clip count and undo depth.
    Status,
    /// List the clips on every track.
    Timeline,
    /// Shorts (vertical clips of the timeline): list, add, edit, crop,
    /// remove, render, and highlight suggestions.
    #[command(subcommand)]
    Short(short::ShortCmd),
    /// Transitions at cuts: add, list, set, remove.
    #[command(subcommand)]
    Transition(transitions::TransitionCmd),
    /// Fade a video or overlay clip in and/or out (its linked audio too).
    Fade(transitions::FadeArgs),
    /// Undo the last step.
    Undo(#[command(flatten)] WriteOpts),
    /// Redo the step after the cursor.
    Redo(#[command(flatten)] WriteOpts),
    /// Add recordings: probe, place at the end of the timeline, build proxies
    /// and waveforms.
    Add(add::AddArgs),
    /// Place the audio streams of recordings already on the timeline that
    /// have no clip yet (one undo step; clips are linked to the video).
    AddStreams(add_streams::AddStreamsArgs),
    /// Build the proxies and waveforms of recordings already in the project
    /// (needed by `roughcut` and `thumbnails`; `add` does this too unless
    /// `--no-wait`).
    Proxies(proxies::ProxiesArgs),
    /// Transcribe the Mic-role audio of recordings with whisper (needs a
    /// build with `--features transcribe` or `transcribe-cuda` and a model from
    /// `vodsmith models download`). Builds missing proxy audio first.
    Transcribe(transcribe::TranscribeArgs),
    /// The game's own voice-over (quest dialogue) while the mic is quiet:
    /// `find` transcribes the Game audio for it, `list` shows it, `boost`
    /// raises the Game track over it.
    #[command(subcommand, name = "voiceover")]
    VoiceOver(voiceover::VoiceOverCmd),
    /// The background jobs: list, cancel, retry, or resume the saved ones.
    Jobs(jobs::JobsArgs),
    /// Export the timeline to an MP4 (NVENC H.264; AAC audio via ffmpeg).
    Render(render::RenderArgs),
    /// Write up to 12 PNG thumbnail candidates from the original recordings
    /// (markers named "thumb", then activity peaks at least 60 s apart).
    Thumbnails(thumbnails::ThumbnailArgs),
    /// Save the video frame at a timeline time as a JPG from the original
    /// recording (`<project>/thumbnails/frames/`). Works while the editor is
    /// open.
    Frame(thumbnail::FrameArgs),
    /// Make the episode thumbnail: `--template` draws the series' thumbnail
    /// layout; `make` uses the Krita template; `layout` shows the layout;
    /// `export` exports the Krita JPG again.
    Thumbnail(thumbnail::ThumbnailArgs),
    /// Write chapters.txt and description.md for the export folder without
    /// rendering (chapters come from chapter markers, the description from the
    /// project metadata).
    ExportText(export_text::ExportTextArgs),
    /// Propose cuts for dead air (silence, no activity, loading screens). Never
    /// applies them.
    Roughcut(roughcut::RoughCutArgs),
    /// Remove the dead air before the first and after the last thing said
    /// (Mic stream only; one undo step). `--dry-run` shows what would go.
    TrimEnds(trim_ends::TrimEndsArgs),
    /// Show, or change with `--set 3=mic`, what each audio track of a
    /// recording is (mic, game, music, ...; one undo step). Tracks count
    /// from 1.
    Roles(roles::RolesArgs),
    /// List the gain presets, or apply one with `--preset "Lower music"` to
    /// audio clips (`c12 c13`) or `--track Music` (one undo step). A preset
    /// multiplies the gain that is already there.
    Gain(gain::GainArgs),
    /// Play clips, a stretch of the timeline (--start/--end) or dead-air
    /// suggestions (--cut) at a constant speed from 0.25x to 16x, `normal`
    /// to undo: `vodsmith speed 4x c12`. The clip keeps its source, so at 4x
    /// it lasts a quarter as long and the clips after it move up (one undo
    /// step).
    Speed(speed::SpeedArgs),
    /// J and L cuts: `vodsmith audio-cut c12 --lead 1s` starts the audio of
    /// c12's linked audio clips a second before its video; `--tail 12f` lets
    /// it run on past the video's end. `0` takes it back. The audio next to
    /// it is trimmed underneath (one undo step).
    AudioCut(jlcut::AudioCutArgs),
    /// Image overlays: `overlay add watermark logo.png`, `overlay add
    /// corner-card --start 30s thanks.png`, `overlay edit c12 --opacity 0.5`.
    /// The image is an absolute path or a series image asset name.
    #[command(subcommand)]
    Overlay(overlay::OverlayCmd),
    /// Punch-in zooms: `punch-in add 1:02:10` zooms the clip there 1.3x for
    /// 3 s with eases (one undo step); `suggest`, `accept` and `reject` work
    /// the suggestions from the game log and the talk.
    #[command(subcommand, name = "punch-in")]
    PunchIn(punch::PunchCmd),
    /// Effects on clips and tracks: kinds, list, add, edit, keys, remove,
    /// move. Key times of a clip effect are relative to the clip; those of a
    /// track effect are timeline time.
    #[command(subcommand)]
    Effect(effect::EffectCmd),
    /// Transcript lines of what is on the timeline (needs a transcript in the
    /// analysis cache).
    Transcript(read::TranscriptArgs),
    /// Game log events on the timeline.
    Events(read::EventsArgs),
    /// Find and attach the game log of a recording (EverQuest, EverQuest
    /// Legends). Needs the `eq-logs` build feature.
    #[cfg(feature = "eq-logs")]
    #[command(subcommand)]
    Logs(logs::LogsCmd),
    /// Suggested cuts and where they land on the timeline.
    Cuts(read::CutsArgs),
    /// Search transcript text and event labels.
    Find(read::FindArgs),
    /// Whisper models for transcription: list or download.
    #[command(subcommand)]
    Models(models::ModelsCmd),
    /// Update the AppImage to the newest release (`--check`: only say
    /// whether there is one). Other builds are updated by whoever built or
    /// packaged them.
    Update(update::UpdateArgs),
    /// Run the MCP server on stdio for an AI agent (e.g. Claude Code). Uses
    /// the running app if there is one, otherwise opens the project itself.
    Mcp,
    #[command(flatten)]
    Edit(edit::EditCmd),
}

const MIN_FPS: f64 = 1.0;
const MAX_FPS: f64 = 240.0;
const MAX_WIDTH: u32 = 7680;
const MAX_HEIGHT: u32 = 4320;

fn parse_fps(s: &str) -> Result<FrameRate, String> {
    let bad = || {
        format!(
            "invalid frame rate {s:?}: expected e.g. 60, 59.94, 23.976 or a fraction like 30000/1001"
        )
    };
    let below = || format!("frame rate {s:?} is below the minimum of {MIN_FPS} fps");
    let above = || format!("frame rate {s:?} is above the maximum of {MAX_FPS} fps");
    let t = s.trim();
    // Anything that is not a number gets the format message; a number that is
    // zero, negative or under the minimum gets the range message.
    let num = |x: &str| x.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    let value = if let Some((n, d)) = t.split_once('/') {
        let (n, d) = (num(n).ok_or_else(bad)?, num(d).ok_or_else(bad)?);
        if n < 0.0 || d < 0.0 {
            return Err(below());
        }
        if d == 0.0 {
            return Err(bad());
        }
        n / d
    } else {
        num(t).ok_or_else(bad)?
    };
    if value < MIN_FPS {
        return Err(below());
    }
    let rate = if let Some((n, d)) = t.split_once('/') {
        FrameRate::new(
            n.trim().parse().map_err(|_| bad())?,
            d.trim().parse().map_err(|_| bad())?,
        )
    } else {
        // A decimal too large for a u32 rate is out of range, not malformed.
        FrameRate::from_decimal(t).ok_or_else(|| if value > MAX_FPS { above() } else { bad() })?
    };
    if !rate.is_valid() {
        return Err(bad());
    }
    let rate = rate.reduced();
    let fps = rate.num as f64 / rate.den as f64;
    if fps < MIN_FPS {
        return Err(below());
    }
    if fps > MAX_FPS {
        return Err(above());
    }
    Ok(rate)
}

/// `--expected-revision`: a whole number, with range messages for the rest.
fn parse_revision(s: &str) -> Result<u64, String> {
    let t = s.trim();
    if t.starts_with('-') && t[1..].bytes().all(|b| b.is_ascii_digit()) && t.len() > 1 {
        return Err(format!("revision {s:?} must not be negative"));
    }
    t.parse::<u64>().map_err(|e| match e.kind() {
        std::num::IntErrorKind::PosOverflow => format!("revision {s:?} is too large"),
        _ => format!("{s:?} is not a whole number"),
    })
}

fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let bad = || format!("invalid size {s:?}: expected WIDTHxHEIGHT, e.g. 2560x1440");
    if s.trim().starts_with('-') {
        return Err(format!("size {s:?}: width and height must be at least 2"));
    }
    let (w, h) = s.split_once(['x', 'X']).ok_or_else(bad)?;
    let (w, h): (u32, u32) = (
        w.trim().parse().map_err(|_| bad())?,
        h.trim().parse().map_err(|_| bad())?,
    );
    if w < 2 || h < 2 {
        return Err(format!("size {s:?}: width and height must be at least 2"));
    }
    if w.max(h) > MAX_WIDTH || w.min(h) > MAX_HEIGHT {
        return Err(format!(
            "size {s:?} is above the maximum of {MAX_WIDTH}x{MAX_HEIGHT} (either orientation)"
        ));
    }
    if w % 2 != 0 || h % 2 != 0 {
        return Err(format!(
            "size {s:?} must have an even width and height (the encoder needs even sizes)"
        ));
    }
    Ok((w, h))
}

pub fn run(cli: Cli) -> Result<()> {
    let common = cli.common;
    let command = cli.command.expect("checked by main");
    vodsmith_core::lock::set_process_kind(if matches!(command, Command::Mcp) {
        vodsmith_core::lock::LockKind::Mcp
    } else {
        vodsmith_core::lock::LockKind::Cli
    });
    match command {
        Command::New { dir, fps, size } => new_project(dir, fps, size, &common),
        Command::Settings(args) => settings::run(args, &common),
        Command::Episode(args) => episode::run(args, &common),
        Command::Series(cmd) => series::run(cmd, &common),
        Command::Sounds(cmd) => sounds::run(cmd, &common),
        Command::Outro(cmd) => outro::run(cmd, &common),
        Command::Queue(cmd) => queue::run(cmd, &common),
        Command::Library(args) => library::run(args, &common),
        #[cfg(feature = "nox")]
        Command::Nox(cmd) => nox::run(cmd, &common),
        Command::Youtube(args) => youtube::run(args, &common),
        Command::Media(cmd) => relink::run_media(cmd, &common),
        Command::Relink(args) => relink::run(args, &common),
        Command::Status => status(&common),
        Command::Timeline => timeline(&common),
        Command::Transition(cmd) => transitions::run(cmd, &common),
        Command::Fade(args) => transitions::fade(args, &common),
        Command::Undo(w) => step(&common, true, &w),
        Command::Redo(w) => step(&common, false, &w),
        Command::Add(args) => add::run(args, &common),
        Command::AddStreams(args) => add_streams::run(args, &common),
        Command::Proxies(args) => proxies::run(args, &common),
        Command::Transcribe(args) => transcribe::run(args, &common),
        Command::VoiceOver(cmd) => voiceover::run(cmd, &common),
        Command::Jobs(args) => jobs::run(args, &common),
        Command::Render(args) => render::run(args, &common),
        Command::Thumbnails(args) => thumbnails::run(args, &common),
        Command::Frame(args) => thumbnail::frame(args, &common),
        Command::Thumbnail(args) => thumbnail::run(args, &common),
        Command::ExportText(args) => export_text::run(args, &common),
        Command::Roughcut(args) => roughcut::run(args, &common),
        Command::TrimEnds(args) => trim_ends::run(args, &common),
        Command::Roles(args) => roles::run(args, &common),
        Command::Gain(args) => gain::run(args, &common),
        Command::Speed(args) => speed::run(args, &common),
        Command::AudioCut(args) => jlcut::run(args, &common),
        Command::Overlay(cmd) => overlay::run(cmd, &common),
        Command::PunchIn(cmd) => punch::run(cmd, &common),
        Command::Effect(cmd) => effect::run(cmd, &common),
        Command::Short(cmd) => short::run(cmd, &common),
        Command::Transcript(args) => read::transcript(args, &common),
        Command::Events(args) => read::events(args, &common),
        #[cfg(feature = "eq-logs")]
        Command::Logs(cmd) => logs::run(cmd, &common),
        Command::Cuts(args) => read::cuts(args, &common),
        Command::Find(args) => read::find(args, &common),
        Command::Models(cmd) => models::run(cmd, &common),
        Command::Update(args) => update::run(args, &common),
        Command::Mcp => mcp::run(&common),
        Command::Edit(cmd) => edit::run(cmd, &common),
    }
}

pub fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    // Through a `Value` so the key order is the same in both modes (the API
    // hands diffs over as JSON).
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::to_value(v)?)?
    );
    Ok(())
}

fn new_project(
    dir: PathBuf,
    fps: Option<FrameRate>,
    size: Option<(u32, u32)>,
    common: &Common,
) -> Result<()> {
    // Chosen on the command line: adding recordings keeps these (Q9).
    let explicit = fps.is_some() || size.is_some();
    let fps = fps.unwrap_or(FrameRate::new(60, 1));
    let size = size.unwrap_or((2560, 1440));
    let mut settings = ProjectSettings::new(fps, size.0, size.1);
    settings.explicit = explicit;
    let mut notes: Vec<String> = Vec::new();
    let abs_dir = std::path::absolute(&dir).unwrap_or_else(|_| dir.clone());
    if let Ok(abs) = std::path::absolute(&dir) {
        if abs
            .components()
            .any(|c| vodsmith_core::io::is_state_dir_name(c.as_os_str()))
        {
            return Err(bad_request(format!(
                "cannot create a project in {}: it is inside a project's .vodsmith state directory",
                dir.display()
            )));
        }
        if let Some(parent) = abs
            .ancestors()
            .skip(1)
            .find(|a| vodsmith_core::io::ProjectPaths::is_project(a))
        {
            let note = format!(
                "{} is inside the project in {}",
                dir.display(),
                parent.display()
            );
            if !common.json {
                eprintln!("note: {note}");
            }
            notes.push(note);
        }
    }
    let session = ProjectSession::create(&dir, settings)
        .with_context(|| format!("cannot create a project in {}", dir.display()))?;
    let p = session.project();
    let out = NewOut {
        path: abs_dir.display().to_string(),
        notes,
        revision: p.revision,
        fps: fps.into(),
        width: size.0,
        height: size.1,
        tracks: p.tracks.iter().map(|t| track_out(p, t)).collect(),
    };
    if common.json {
        return print_json(&out);
    }
    println!(
        "created project in {} ({}x{} at {}/{} fps, {} tracks)",
        out.path,
        size.0,
        size.1,
        fps.num,
        fps.den,
        out.tracks.len()
    );
    Ok(())
}

/// The project as the commands show it: from the running app if there is one,
/// else from the file.
fn snapshot(common: &Common) -> Result<ProjectView> {
    if let Some(api) = live::Api::running(common)? {
        return api.project();
    }
    let s = project::open_read(common.project.as_deref())?;
    let st = s.stack();
    Ok(ProjectView {
        path: s.paths().root().display().to_string(),
        project: s.project().clone(),
        undo_depth: st.undo_steps(),
        redo_depth: st.redo_steps(),
    })
}

fn status(common: &Common) -> Result<()> {
    let v = snapshot(common)?;
    let p = &v.project;
    let duration = p.timeline_duration();
    let out = StatusOut {
        path: v.path.clone(),
        revision: p.revision,
        duration_ns: duration.0,
        duration: duration.to_timecode(p.settings.fps),
        fps: p.settings.fps.into(),
        width: p.settings.width,
        height: p.settings.height,
        tracks: p.tracks.iter().map(|t| track_out(p, t)).collect(),
        clips: p.clips.len(),
        assets: p.assets.len(),
        markers: p.markers.len(),
        transitions: p.transitions.len(),
        undo_depth: v.undo_depth,
        redo_depth: v.redo_depth,
        series: p.metadata.series.clone(),
        episode: p.metadata.episode,
        subtitle: p.metadata.subtitle.clone(),
        media: p.assets.iter().map(output::media_out).collect(),
        warnings: vodsmith_core::edit::youtube_warnings(&p.metadata),
    };
    if common.json {
        return print_json(&out);
    }
    println!("project   {}", out.path);
    if out.series.is_some() || out.episode.is_some() {
        println!(
            "episode   {} #{}{}",
            out.series.as_deref().unwrap_or("(no series)"),
            out.episode.map_or("-".to_string(), |e| e.to_string()),
            out.subtitle
                .as_deref()
                .map(|s| format!(" {s}"))
                .unwrap_or_default()
        );
    }
    println!("revision  {}", out.revision);
    println!("duration  {}", out.duration);
    println!(
        "format    {}x{} at {}/{} fps",
        out.width, out.height, out.fps.num, out.fps.den
    );
    println!(
        "clips     {} ({} assets, {} markers)",
        out.clips, out.assets, out.markers
    );
    if out.transitions > 0 {
        println!("transitions {}", out.transitions);
    }
    println!("undo      {} (redo {})", out.undo_depth, out.redo_depth);
    println!("tracks");
    let w = out.tracks.iter().map(|t| t.name.len()).max().unwrap_or(0);
    for t in &out.tracks {
        let mut flags = String::new();
        if t.muted {
            flags.push_str(" muted");
        }
        if t.solo {
            flags.push_str(" solo");
        }
        let gain = if t.kind == "audio" {
            format!("  gain {}", vodsmith_core::model::format_gain(t.gain))
        } else {
            String::new()
        };
        println!(
            "  {:<4} {:<w$}  {:<7} {} {}{gain}{flags}",
            t.id,
            t.name,
            t.kind,
            t.clips,
            if t.clips == 1 { "clip" } else { "clips" }
        );
    }
    for w in &out.warnings {
        println!("warning   {w}");
    }
    if !out.media.is_empty() {
        println!("media");
        for m in &out.media {
            println!("  {}  {}", m.asset, m.path);
            println!("       cache_key    {}", m.cache_key);
            println!(
                "       content_key  {}",
                m.content_key.as_deref().unwrap_or("-")
            );
            match &m.recorded_start {
                Some(r) => println!("       recorded     {} ({})", r.local, r.source),
                None => println!("       recorded     -"),
            }
        }
    }
    Ok(())
}

fn timeline(common: &Common) -> Result<()> {
    let v = snapshot(common)?;
    let p = &v.project;
    let out = TimelineOut {
        revision: p.revision,
        fps: p.settings.fps.into(),
        duration_ns: p.timeline_duration().0,
        tracks: p
            .tracks
            .iter()
            .map(|t| TimelineTrackOut {
                track: track_out(p, t),
                items: p
                    .clips_on_track(t.id)
                    .iter()
                    .map(|c| clip_out(p, c))
                    .collect(),
            })
            .collect(),
        markers: p
            .markers
            .iter()
            .map(|m| MarkerOut {
                id: m.id.to_string(),
                at_ns: m.at.0,
                at: m.at.to_timecode(p.settings.fps),
                name: m.name.clone(),
                kind: match m.kind {
                    MarkerKind::Note => "note",
                    MarkerKind::Chapter => "chapter",
                    MarkerKind::Thumbnail => "thumbnail",
                },
            })
            .collect(),
        transitions: p
            .transitions
            .iter()
            .map(|t| output::transition_out(p, t))
            .collect(),
    };
    if common.json {
        return print_json(&out);
    }
    println!(
        "revision {}  duration {}",
        out.revision,
        Ns(out.duration_ns).to_timecode(p.settings.fps)
    );
    for t in &out.tracks {
        println!("{} {} ({})", t.track.id, t.track.name, t.track.kind);
        if t.items.is_empty() {
            println!("  (empty)");
        }
        for c in &t.items {
            let src = std::path::Path::new(&c.source)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                // Titles have no file: show their text.
                .or_else(|| c.label.clone())
                .unwrap_or_default();
            let stream = c.stream_index.map(|s| format!(":{s}")).unwrap_or_default();
            let gain = if c.gain != 1.0 {
                format!("  gain {}", vodsmith_core::model::format_gain(c.gain))
            } else {
                String::new()
            };
            let fades = match (c.fade_in_ns, c.fade_out_ns) {
                (0, 0) => String::new(),
                (i, o) => format!("  fade in {} out {}", Ns(i).to_clock(), Ns(o).to_clock()),
            };
            println!(
                "  {:<5} {} - {}  {}{}{gain}{fades}  {}",
                c.id,
                c.start,
                c.end,
                src,
                stream,
                c.link_group
                    .as_deref()
                    .map(|l| format!("link {l}"))
                    .unwrap_or_default()
            );
        }
    }
    for m in &out.markers {
        println!("marker {:<5} {}  {} ({})", m.id, m.at, m.name, m.kind);
    }
    for t in &out.transitions {
        println!("transition {}", transitions::transition_line(t));
    }
    Ok(())
}

fn step(common: &Common, undo: bool, opts: &WriteOpts) -> Result<()> {
    let author = if opts.agent {
        Author::Agent
    } else {
        Author::User
    };
    let outcome = match live::Api::running(common)? {
        Some(api) => {
            let (revision, w) = api.step(undo, author, opts.expected_revision)?;
            match w {
                Some(w) => return report_written(revision, &w, common.json),
                None => return nothing_to_step(undo, revision, common.json),
            }
        }
        None => {
            let mut s = project::open(common.project.as_deref())?;
            let done = if undo {
                s.undo_as(author, opts.expected_revision)
            } else {
                s.redo_as(author, opts.expected_revision)
            };
            match done? {
                Some(o) => return report(&o, common.json),
                None => s.revision(),
            }
        }
    };
    nothing_to_step(undo, outcome, common.json)
}

fn nothing_to_step(undo: bool, revision: u64, json: bool) -> Result<()> {
    if json {
        return print_json(&WriteOut {
            revision,
            summary: None,
            notes: vec![format!(
                "nothing to {} (revision {revision})",
                if undo { "undo" } else { "redo" }
            )],
            diff: None,
        });
    }
    let word = if undo { "undo" } else { "redo" };
    println!("nothing to {word} (revision {revision})");
    Ok(())
}

/// Prints what a write did: summary, diff lines and the new revision.
pub fn report(o: &Outcome, json: bool) -> Result<()> {
    print_write(
        o.revision,
        &o.summary,
        &o.notes,
        &o.diff.summary(),
        serde_json::to_value(&o.diff)?,
        json,
    )
}

fn report_written(revision: u64, w: &live::Written, json: bool) -> Result<()> {
    print_write(
        revision,
        &w.summary,
        &w.notes,
        &w.diff_summary,
        w.diff.clone(),
        json,
    )
}

fn print_write(
    revision: u64,
    summary: &str,
    notes: &[String],
    diff_summary: &str,
    diff: serde_json::Value,
    json: bool,
) -> Result<()> {
    if json {
        return print_json(&WriteOut {
            revision,
            summary: Some(summary.to_string()),
            notes: notes.to_vec(),
            diff: Some(diff),
        });
    }
    println!("{summary}");
    for n in notes {
        println!("note: {n}");
    }
    print!("{diff_summary}");
    println!("revision {revision}");
    Ok(())
}

/// Runs one command as the right author and reports it: through the running
/// app if there is one, else on the project file.
pub fn execute(
    common: &Common,
    w: &WriteOpts,
    build: impl FnOnce(&Project) -> Result<EditCommand>,
) -> Result<()> {
    let author = if w.agent { Author::Agent } else { Author::User };
    if let Some(api) = live::Api::running(common)? {
        let cmd = build(&api.project()?.project)?;
        let (revision, written) = api.edit(cmd, author, w.expected_revision)?;
        return report_written(revision, &written, common.json);
    }
    let mut s = project::open(common.project.as_deref())?;
    let cmd = build(s.project())?;
    let o = s.execute(cmd, author, None, w.expected_revision)?;
    report(&o, common.json)
}

/// An invalid-argument error (`bad_request` in `--json` output).
pub fn bad_request(msg: impl Into<String>) -> anyhow::Error {
    CodedError::new("bad_request", msg).into()
}

/// Parses `--from` / `--to` into a timeline range, checking each flag by name:
/// not negative, inside the timeline, and `--to` after `--from`. Both ends are
/// snapped to frames before they are compared with the end of the timeline, so
/// `--to` a hair past the end is the end.
pub fn parse_range(p: &Project, from: Option<&str>, to: Option<&str>) -> Result<Option<Range>> {
    parse_range_opts(p, from, to, false)
}

/// [`parse_range`]; with `clamp_to`, a `--to` past the end is cut to the end
/// with a warning on stderr instead of being an error.
pub fn parse_range_opts(
    p: &Project,
    from: Option<&str>,
    to: Option<&str>,
    clamp_to: bool,
) -> Result<Option<Range>> {
    if from.is_none() && to.is_none() {
        return Ok(None);
    }
    let fps = p.settings.fps;
    let duration = fps.snap(p.timeline_duration());
    let parse = |s: &str, what: &str| -> Result<Ns> {
        let t = parse_time(s, fps).map_err(|e| bad_request(format!("--{what} {s:?}: {e}")))?;
        if t < Ns::ZERO {
            return Err(bad_request(format!("--{what} {s:?} must not be negative")));
        }
        Ok(t)
    };
    let start = from.map(|s| parse(s, "from")).transpose()?;
    let end = to.map(|s| parse(s, "to")).transpose()?;
    if let (Some(s), Some(raw)) = (start, from)
        && fps.snap(s) >= duration
    {
        return Err(bad_request(format!(
            "--from {raw:?} is at or past the end of the timeline ({})",
            duration.to_clock()
        )));
    }
    if let (Some(e), Some(raw)) = (end, to)
        && fps.snap(e) > duration
    {
        if !clamp_to {
            return Err(bad_request(format!(
                "--to {raw:?} is past the end of the timeline ({})",
                duration.to_clock()
            )));
        }
        eprintln!(
            "warning: --to {raw:?} is past the end of the timeline ({}); using the end",
            duration.to_clock()
        );
    }
    let start = start.unwrap_or(Ns::ZERO);
    // Within a frame of the end counts as the end.
    let end = end.map_or(duration, |e| e.min(duration));
    if end <= start {
        if from.is_some() {
            return Err(bad_request("--to must be after --from"));
        }
        return Err(bad_request(
            "--to must be after the start of the timeline (0:00)",
        ));
    }
    Ok(Some(Range::new(start, end)))
}

/// Fails with `revision_mismatch` unless the project is at `expected`.
pub fn check_expected_revision(s: &ProjectSession, expected: Option<u64>) -> Result<()> {
    if let Some(expected) = expected
        && expected != s.revision()
    {
        return Err(CodedError::new(
            "revision_mismatch",
            format!(
                "revision mismatch: expected {expected}, the project is at {}",
                s.revision()
            ),
        )
        .into());
    }
    Ok(())
}

/// Parses a time argument at the project's frame rate.
pub fn time_arg(p: &Project, text: &str) -> Result<Ns> {
    Ok(parse_time(text, p.settings.fps)?)
}

#[derive(Clone, Copy, ValueEnum)]
pub enum EdgeArg {
    In,
    Out,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_and_size_parse() {
        assert_eq!(parse_fps("60").unwrap(), FrameRate::new(60, 1));
        assert_eq!(parse_fps("59.94").unwrap(), FrameRate::new(60000, 1001));
        assert_eq!(
            parse_fps("30000/1001").unwrap(),
            FrameRate::new(30000, 1001)
        );
        assert!(parse_fps("0").is_err());
        assert!(parse_fps("fast").is_err());
        assert_eq!(parse_size("2560x1440").unwrap(), (2560, 1440));
        assert!(parse_size("2560").is_err());
        assert!(parse_size("0x10").is_err());
        assert_eq!(parse_size("7680x4320").unwrap(), (7680, 4320));
        assert!(parse_size("99999x99999").is_err());
        assert_eq!(parse_size("4320x7680").unwrap(), (4320, 7680));
        assert!(parse_size("7680x7680").is_err());
        assert!(parse_size("1921x1080").is_err());
        assert!(parse_size("1920x1081").is_err());
        assert!(parse_fps("240").is_ok());
        assert!(parse_fps("1000000").is_err());
        assert!(parse_fps("4800/1").is_err());
    }

    #[test]
    fn fps_too_large_for_a_u32_rate_is_above_the_maximum() {
        // 4290676.32 is the NTSC rate 4294967000/1001, the largest whose
        // numerator fits a u32; the decimals either side straddle that limit.
        for s in ["4290675.32", "4290676.32", "4290677.32", "999999999.999"] {
            let e = parse_fps(s).unwrap_err();
            assert!(e.contains("above the maximum"), "{s}: {e}");
        }
    }
}
