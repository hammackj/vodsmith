//! Ingest: probe a recording, put it on the timeline and queue its proxy and
//! waveform jobs. Shared by the CLI and, later, the editor.
//!
//! Steps: [`prepare`] (probe + asset key), pick roles ([`resolve_roles`]),
//! [`place`] (one undo step on the timeline), then [`spawn_derived_jobs`].

use std::path::{Path, PathBuf};

use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::RecordedStart;
use vodsmith_core::model::{
    Asset, AssetId, AudioRole, Author, Clip, ClipId, LinkId, Project, TrackId, TrackKind,
};
use vodsmith_core::session::{ProjectSession, SessionError};
use vodsmith_core::time::{FrameRate, Ns};

use crate::cache::{ArtifactKind, CacheDb, file_keys};
use crate::error::MediaError;
use crate::jobs::{JobId, JobKind, JobQueue, JobState};
use crate::logevents::estimate_anchor_for_file;
use crate::probe::{ProbeResult, probe};
use crate::proxy::{AudioProxyJob, ProxyJob};
use crate::roles::RoleDefaults;
use crate::waveform::WaveformJob;

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    #[error(transparent)]
    Media(#[from] MediaError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(
        "{path}: {count} {} given but the file has {streams} audio {}",
        plural(*.count, "role"),
        plural(*.streams, "stream")
    )]
    TooManyRoles {
        path: PathBuf,
        count: usize,
        streams: usize,
    },
    #[error(
        "{path}: {count} {} given but the file has {streams} audio {}; give one role per stream (use `unused` to skip one)",
        plural(*.count, "role"),
        plural(*.streams, "stream")
    )]
    TooFewRoles {
        path: PathBuf,
        count: usize,
        streams: usize,
    },
    #[error("{0}: nothing to place (no video, and every audio stream is unused)")]
    NothingToPlace(PathBuf),
    #[error("asset {0} is not in the project")]
    UnknownAsset(AssetId),
    #[error("{0}")]
    NothingMissing(String),
    #[error("{0}: the file is shorter than one project frame")]
    TooShort(PathBuf),
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

/// A probed file, ready to be placed.
#[derive(Debug, Clone)]
pub struct Prepared {
    /// Canonical path.
    pub path: PathBuf,
    pub key: String,
    /// Durable identity, taken now and never recomputed.
    pub content_key: String,
    /// File size in bytes, taken with the keys.
    pub size: u64,
    /// Recording start estimated now from the file.
    pub recorded_start: Option<RecordedStart>,
    pub probe: ProbeResult,
}

/// Probes `path` and computes its cache key.
pub fn prepare(path: &Path) -> Result<Prepared, IngestError> {
    let path = std::fs::canonicalize(path).map_err(|e| MediaError::io(path, e))?;
    if path.is_dir() {
        return Err(MediaError::Probe {
            path: path.clone(),
            msg: "is a directory, not a media file".into(),
        }
        .into());
    }
    let probe = probe(&path)?;
    let (key, content_key) = file_keys(&path)?;
    let size = std::fs::metadata(&path)
        .map_err(|e| MediaError::io(&path, e))?
        .len();
    let recorded_start =
        estimate_anchor_for_file(&path, probe.recorded_at.as_deref(), probe.duration)
            .map(RecordedStart::from);
    Ok(Prepared {
        path,
        key,
        content_key,
        size,
        recorded_start,
        probe,
    })
}

/// Checks that `roles` has one role per audio stream of the file.
pub fn check_roles(
    prepared: &Prepared,
    roles: &[AudioRole],
) -> Result<Vec<AudioRole>, IngestError> {
    let streams = prepared.probe.audio.len();
    let (path, count) = (prepared.path.clone(), roles.len());
    if count > streams {
        return Err(IngestError::TooManyRoles {
            path,
            count,
            streams,
        });
    }
    if count < streams {
        return Err(IngestError::TooFewRoles {
            path,
            count,
            streams,
        });
    }
    Ok(roles.to_vec())
}

/// Explicit roles when given (checked, and remembered for this stream layout
/// right away), else the saved default or heuristic. The CLI instead uses
/// [`check_roles`] and remembers the roles only once they were placed.
pub fn resolve_roles(
    prepared: &Prepared,
    explicit: Option<&[AudioRole]>,
    defaults: &mut RoleDefaults,
) -> Result<Vec<AudioRole>, IngestError> {
    match explicit {
        Some(roles) => {
            let full = check_roles(prepared, roles)?;
            defaults.remember(&prepared.probe, &full)?;
            Ok(full)
        }
        None => Ok(defaults.suggest(&prepared.probe)),
    }
}

#[derive(Debug, Clone)]
pub struct IngestOptions {
    /// Place only streams with these roles (`None`: every stream whose role is
    /// not `Unused`, each on its own track).
    pub only_roles: Option<Vec<AudioRole>>,
    pub author: Author,
}

impl Default for IngestOptions {
    fn default() -> Self {
        IngestOptions {
            only_roles: None,
            author: Author::User,
        }
    }
}

/// What [`place`] did.
#[derive(Debug, Clone)]
pub struct Ingested {
    pub asset: AssetId,
    /// False when the project already had this file and it was reused.
    pub asset_added: bool,
    pub key: String,
    pub path: PathBuf,
    pub roles: Vec<AudioRole>,
    pub probe: ProbeResult,
    pub link_group: Option<LinkId>,
    pub clips: Vec<ClipId>,
    /// Timeline range the recording now occupies.
    pub start: Ns,
    pub duration: Ns,
    /// Audio stream indices with a role other than `Unused` (waveform targets).
    pub waveform_streams: Vec<u32>,
    /// Audio streams that were not placed, and why.
    pub skipped: Vec<String>,
    /// Informational notes: settings adopted, tracks created muted, format
    /// mismatches, and so on.
    pub notes: Vec<String>,
    pub revision: u64,
}

fn role_track_name(role: AudioRole) -> &'static str {
    match role {
        AudioRole::Mix => "Mix",
        AudioRole::Mic => "Mic",
        AudioRole::Game => "Game",
        AudioRole::Music => "Music",
        AudioRole::Other => "Other",
        AudioRole::Unused => "Unused",
    }
}

/// A stream that gets a clip: the `ordinal`-th stream of its role in this
/// recording decides which of the role's tracks it uses.
#[derive(Debug, Clone)]
struct Picked {
    stream: u32,
    role: AudioRole,
    ordinal: usize,
    title: Option<String>,
}

/// Order of audio tracks, top to bottom: Mic, Game, Music, Other, Mix last.
fn role_rank(role: Option<AudioRole>) -> u8 {
    match role {
        Some(AudioRole::Mic) => 0,
        Some(AudioRole::Game) => 1,
        Some(AudioRole::Music) => 2,
        Some(AudioRole::Other) | None => 3,
        Some(AudioRole::Mix) => 4,
        Some(AudioRole::Unused) => 5,
    }
}

/// The streams to place: every one whose role is not `Unused` (and, with
/// `only`, is listed), numbered per role.
fn pick(
    streams: impl Iterator<Item = (u32, Option<String>, AudioRole)>,
    only: Option<&[AudioRole]>,
) -> Vec<Picked> {
    let mut out: Vec<Picked> = Vec::new();
    for (stream, title, role) in streams {
        if role == AudioRole::Unused || only.is_some_and(|o| !o.contains(&role)) {
            continue;
        }
        let ordinal = out.iter().filter(|p| p.role == role).count();
        out.push(Picked {
            stream,
            role,
            ordinal,
            title,
        });
    }
    out
}

/// Track name: the role ("Mic", "Game", "Music", "Mix"); for `Other` the
/// stream's own title when it has one ("Discord"). Later tracks of the same
/// role get " 2", " 3", ...
fn track_name(p: &Picked) -> String {
    let base = match (p.role, p.title.as_deref().map(str::trim)) {
        (AudioRole::Other, Some(t)) if !t.is_empty() => t.to_string(),
        _ => role_track_name(p.role).to_string(),
    };
    if p.ordinal == 0 {
        base
    } else {
        format!("{base} {}", p.ordinal + 1)
    }
}

/// The `ordinal`-th audio track with `role`, top to bottom.
fn audio_track_for(project: &Project, role: AudioRole, ordinal: usize) -> Option<TrackId> {
    project
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio && t.role == Some(role))
        .nth(ordinal)
        .map(|t| t.id)
}

/// Where a new track for `role` goes so the audio tracks stay in role order.
fn audio_insert_index(project: &Project, role: AudioRole) -> usize {
    let rank = role_rank(Some(role));
    let audio: Vec<(usize, &vodsmith_core::model::Track)> = project
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.kind == TrackKind::Audio)
        .collect();
    if let Some((i, _)) = audio.iter().rev().find(|(_, t)| role_rank(t.role) <= rank) {
        i + 1
    } else if let Some((i, _)) = audio.first() {
        *i
    } else {
        project.tracks.len()
    }
}

/// Makes sure every picked stream has its track, creating missing ones in
/// role order (the Mix track muted when `mute_mix`). Applies the commands to
/// `work` and appends them to `all`; notes about new tracks go to `notes`.
fn ensure_tracks(
    work: &mut Project,
    picked: &[Picked],
    mute_mix: bool,
    all: &mut Vec<EditCommand>,
    notes: &mut Vec<String>,
) -> Result<Vec<TrackId>, IngestError> {
    // Role defaults: the starting gain of a new track, off unless set.
    let gains = crate::gain_presets::GainSettings::load_or_default();
    ensure_tracks_with(work, picked, mute_mix, &gains, all, notes)
}

/// [`ensure_tracks`] with the user's gain settings given.
fn ensure_tracks_with(
    work: &mut Project,
    picked: &[Picked],
    mute_mix: bool,
    gains: &crate::gain_presets::GainSettings,
    all: &mut Vec<EditCommand>,
    notes: &mut Vec<String>,
) -> Result<Vec<TrackId>, IngestError> {
    let mut ids = Vec::new();
    for p in picked {
        // A role the user mutes by default (Discord, say), unless it is all
        // the recording has. The Mix has its own rule (`mute_mix`).
        let mute_role = p.role != AudioRole::Mix
            && gains.role_muted(p.role)
            && picked.iter().any(|q| q.role != p.role);
        if let Some(id) = audio_track_for(work, p.role, p.ordinal) {
            // A new project's own Mic and Game tracks count as new while
            // nothing is on them and they are still at unity.
            let fresh = work.track(id).is_some_and(|t| t.gain == 1.0)
                && !work.clips.iter().any(|c| c.track == id);
            if fresh && let Some(g) = gains.role_gain(p.role).filter(|g| *g != 1.0) {
                let cmd = EditCommand::SetTrackMix {
                    id,
                    muted: None,
                    solo: None,
                    gain: Some(g),
                };
                cmd.clone().apply(work).map_err(SessionError::from)?;
                all.push(cmd);
                notes.push(format!(
                    "track {} starts at {} (your role default)",
                    work.track(id).map(|t| t.name.as_str()).unwrap_or(""),
                    vodsmith_core::gain::describe_gain(g)
                ));
            }
            if fresh && mute_role {
                mute_new_track(work, id, all, notes)?;
            }
            ids.push(id);
            continue;
        }
        let index = audio_insert_index(work, p.role);
        let name = track_name(p);
        let cmd = EditCommand::AddTrack {
            kind: TrackKind::Audio,
            name: name.clone(),
            role: Some(p.role),
            index: Some(index),
        };
        cmd.clone().apply(work).map_err(SessionError::from)?;
        all.push(cmd);
        let id = work.tracks[index].id;
        if p.role == AudioRole::Mix && mute_mix {
            let cmd = EditCommand::SetTrackMix {
                id,
                muted: Some(true),
                solo: None,
                gain: None,
            };
            cmd.clone().apply(work).map_err(SessionError::from)?;
            all.push(cmd);
            notes.push(format!(
                "track {name} was created muted: OBS's mix duplicates the other streams (unmute it in the track header to use it)"
            ));
        }
        if mute_role {
            mute_new_track(work, id, all, notes)?;
        }
        if let Some(g) = gains.role_gain(p.role).filter(|g| *g != 1.0) {
            let cmd = EditCommand::SetTrackMix {
                id,
                muted: None,
                solo: None,
                gain: Some(g),
            };
            cmd.clone().apply(work).map_err(SessionError::from)?;
            all.push(cmd);
            notes.push(format!(
                "track {name} starts at {} (your role default)",
                vodsmith_core::gain::describe_gain(g)
            ));
        }
        ids.push(id);
    }
    Ok(ids)
}

/// Mutes the new track `id` (its role starts muted).
fn mute_new_track(
    work: &mut Project,
    id: TrackId,
    all: &mut Vec<EditCommand>,
    notes: &mut Vec<String>,
) -> Result<(), IngestError> {
    let cmd = EditCommand::SetTrackMix {
        id,
        muted: Some(true),
        solo: None,
        gain: None,
    };
    cmd.clone().apply(work).map_err(SessionError::from)?;
    all.push(cmd);
    notes.push(format!(
        "track {} was created muted (your role default; unmute it in the track header to use it)",
        work.track(id).map(|t| t.name.as_str()).unwrap_or("")
    ));
    Ok(())
}

/// What [`place`] works out before it edits anything.
struct Plan {
    roles: Vec<AudioRole>,
    existing: Option<Asset>,
    duration: Ns,
    picked: Vec<Picked>,
    skipped: Vec<String>,
    notes: Vec<String>,
    has_video: bool,
}

fn plan(
    project: &Project,
    prepared: &Prepared,
    roles: &[AudioRole],
    opts: &IngestOptions,
) -> Result<Plan, IngestError> {
    let fps = project.settings.fps;
    let existing = project
        .assets
        .iter()
        .find(|a| a.cache_key == prepared.key)
        .cloned();
    // A reused asset keeps the roles it was added with.
    let roles: Vec<AudioRole> = match &existing {
        Some(a) => a.audio.iter().map(|s| s.role).collect(),
        None => roles.to_vec(),
    };

    let duration = fps.frame_to_ns(fps.ns_to_frame_floor(prepared.probe.duration));
    if duration.0 <= 0 {
        return Err(IngestError::TooShort(prepared.path.clone()));
    }

    let picked = pick(
        prepared
            .probe
            .audio
            .iter()
            .zip(&roles)
            .map(|(a, r)| (a.index, a.title.clone(), *r)),
        opts.only_roles.as_deref(),
    );
    let has_video = prepared.probe.video.is_some();
    if !has_video && picked.is_empty() {
        return Err(IngestError::NothingToPlace(prepared.path.clone()));
    }
    let mut notes = Vec::new();
    if picked.is_empty()
        && let Some(only) = opts.only_roles.as_deref()
        && roles.iter().any(|r| *r != AudioRole::Unused)
    {
        let names: Vec<&str> = only.iter().map(|r| role_track_name(*r)).collect();
        notes.push(format!(
            "no audio stream matched --only-roles {}",
            names.join(",").to_lowercase()
        ));
    }
    let skipped = prepared
        .probe
        .audio
        .iter()
        .zip(&roles)
        .filter(|(a, r)| **r != AudioRole::Unused && !picked.iter().any(|p| p.stream == a.index))
        .map(|(a, r)| {
            format!(
                "audio stream {} ({}) not placed: --only-roles leaves it out",
                a.index,
                role_track_name(*r).to_lowercase()
            )
        })
        .collect();
    Ok(Plan {
        roles,
        existing,
        duration,
        picked,
        skipped,
        notes,
        has_video,
    })
}

/// Places the recording at the end of the timeline: one video clip plus one
/// audio clip per stream whose role is not `Unused` (each on its own track),
/// in one link group. The whole thing is one undo step.
pub fn place(
    session: &mut ProjectSession,
    prepared: &Prepared,
    roles: &[AudioRole],
    opts: &IngestOptions,
) -> Result<Ingested, IngestError> {
    let files = [(prepared.clone(), roles.to_vec())];
    let mut done = place_batch(session, &files, opts, "Add recording")?;
    Ok(done.remove(0))
}

/// Places several recordings as one undo step. The whole batch is worked out
/// on a copy of the project first and then executed as ONE command, so a file
/// that cannot be placed leaves the session, its revision and its journal
/// untouched.
pub fn place_all(
    session: &mut ProjectSession,
    files: &[(Prepared, Vec<AudioRole>)],
    opts: &IngestOptions,
) -> Result<Vec<Ingested>, IngestError> {
    place_batch(session, files, opts, "Add recordings")
}

fn place_batch(
    session: &mut ProjectSession,
    files: &[(Prepared, Vec<AudioRole>)],
    opts: &IngestOptions,
    label: &str,
) -> Result<Vec<Ingested>, IngestError> {
    let mut work = session.project().clone();
    let mut commands = Vec::new();
    let mut done = Vec::new();
    for (prepared, roles) in files {
        done.push(plan_into(&mut work, &mut commands, prepared, roles, opts)?);
    }
    let group = session.begin_group(opts.author, label);
    let result = session.execute(EditCommand::Batch { commands }, opts.author, None, None);
    session.end_group(group);
    let out = result?;
    for it in &mut done {
        it.revision = out.revision;
    }
    Ok(done)
}

/// Works out the commands that place one recording on `work`, applying each
/// to it (so the next file sees them) and appending them to `commands`.
/// Footage goes before the series outro, when there is one, and
/// the intro and outro are joined to it by the series transition.
pub fn plan_into(
    work: &mut Project,
    commands: &mut Vec<EditCommand>,
    prepared: &Prepared,
    roles: &[AudioRole],
    opts: &IngestOptions,
) -> Result<Ingested, IngestError> {
    // Decision Q9: the first recording on an empty, never-configured
    // project sets its fps and size (in this same undo step). Before the
    // plan, which rounds the length to whole frames of the project's fps: a
    // 30 fps file rounded at the default 60 fps is off the 30 fps grid.
    let mut note = None;
    if let Some((cmd, n)) = adopt_first_recording(work, prepared) {
        cmd.clone().apply(work).map_err(SessionError::from)?;
        commands.push(cmd);
        note = Some(n);
    }
    let plan = plan(work, prepared, roles, opts)?;
    let (mut it, cmds) = place_planned(work, prepared, plan)?;
    commands.extend(cmds);
    for cmd in vodsmith_core::edit::join_transitions(work) {
        cmd.clone().apply(work).map_err(SessionError::from)?;
        commands.push(cmd);
    }
    it.notes.extend(note);
    it.notes.extend(format_mismatch_note(work, prepared));
    Ok(it)
}

/// The `SetProjectSettings` that makes the project match `prepared`'s video,
/// with the note for the user, if the project is still empty and its settings
/// were never chosen (`settings.explicit`) and the video differs from them.
/// `None` otherwise, including when the video's fps or size is outside what
/// the project allows (the mismatch note then explains it).
fn adopt_first_recording(work: &Project, prepared: &Prepared) -> Option<(EditCommand, String)> {
    let v = prepared.probe.video.as_ref()?;
    if work.settings.explicit || !work.clips.is_empty() || !work.markers.is_empty() {
        return None;
    }
    let fps = v.fps.reduced();
    // The encoder needs even sizes: round odd sources down.
    let (width, height) = (v.width & !1, v.height & !1);
    if fps == work.settings.fps && width == work.settings.width && height == work.settings.height {
        return None;
    }
    let cmd = EditCommand::SetProjectSettings {
        fps: Some(fps),
        width: Some(width),
        height: Some(height),
        explicit: Some(false),
        proxy_codec: None,
    };
    // Rejected (e.g. a 16K source): leave the settings alone.
    cmd.clone().apply(&mut work.clone()).ok()?;
    let name = prepared
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some((
        cmd,
        format!(
            "project set to {width}x{height} @ {} fps from {name}",
            fps_text(fps)
        ),
    ))
}

/// A note when `prepared`'s video is not the project's fps or size (it is
/// scaled and retimed to fit); runs after any adoption above.
fn format_mismatch_note(work: &Project, prepared: &Prepared) -> Option<String> {
    let v = prepared.probe.video.as_ref()?;
    let s = &work.settings;
    let retimed = v.fps.reduced() != s.fps.reduced();
    let scaled = v.width & !1 != s.width || v.height & !1 != s.height;
    let verb = match (scaled, retimed) {
        (false, false) => return None,
        (true, false) => "scaled",
        (false, true) => "retimed",
        (true, true) => "scaled and retimed",
    };
    let name = prepared
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(format!(
        "{name} is {}x{} @ {} fps but the project is {}x{} @ {} fps: it is {verb} to fit",
        v.width,
        v.height,
        fps_text(v.fps),
        s.width,
        s.height,
        fps_text(s.fps)
    ))
}

/// `60`, `59.94` (2 decimals at most).
fn fps_text(f: FrameRate) -> String {
    let x = f.num as f64 / f.den as f64;
    let t = format!("{x:.2}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Works out the commands for one recording, applying each to `work` so the
/// next file sees the tracks and ids this one used.
fn place_planned(
    work: &mut Project,
    prepared: &Prepared,
    plan: Plan,
) -> Result<(Ingested, Vec<EditCommand>), IngestError> {
    let Plan {
        roles,
        existing,
        duration,
        picked,
        skipped,
        mut notes,
        has_video,
    } = plan;
    let fps = work.settings.fps;
    // Footage goes before the series outro: the gap is opened here,
    // in the same batch.
    let outro_start = work
        .bookends
        .outro
        .iter()
        .filter_map(|id| work.clip(*id))
        .map(|c| c.timeline_start)
        .min();
    let mut gap = None;
    let start = match outro_start {
        Some(at) => {
            let cmd = EditCommand::InsertGap {
                at,
                len: fps.frame_to_ns(fps.ns_to_frame_floor(duration)),
            };
            cmd.clone().apply(work).map_err(SessionError::from)?;
            gap = Some(cmd);
            at
        }
        None => work.timeline_duration(),
    };
    let (asset, asset_added, link_group, clips, mut commands) = place_in_group(
        work,
        prepared,
        Placement {
            roles: &roles,
            existing,
            duration,
            start,
            picked: &picked,
            has_video,
        },
        &mut notes,
    )?;
    if let Some(cmd) = gap {
        commands.insert(0, cmd);
    }

    Ok((
        Ingested {
            asset,
            asset_added,
            key: prepared.key.clone(),
            path: prepared.path.clone(),
            waveform_streams: picked.iter().map(|p| p.stream).collect(),
            roles,
            probe: prepared.probe.clone(),
            link_group,
            clips,
            start,
            duration,
            skipped,
            notes,
            revision: work.revision,
        },
        commands,
    ))
}

type Placed = (AssetId, bool, Option<LinkId>, Vec<ClipId>, Vec<EditCommand>);

/// Where and how one recording goes on the timeline: its roles and the
/// streams picked for them, the asset it already is (if any), and its span.
struct Placement<'a> {
    roles: &'a [AudioRole],
    existing: Option<Asset>,
    duration: Ns,
    start: Ns,
    picked: &'a [Picked],
    has_video: bool,
}

fn place_in_group(
    work: &mut Project,
    prepared: &Prepared,
    placement: Placement<'_>,
    notes: &mut Vec<String>,
) -> Result<Placed, IngestError> {
    let Placement {
        roles,
        existing,
        duration,
        start,
        picked,
        has_video,
    } = placement;
    let mut all = Vec::new();
    // The Mix track duplicates the others: muted unless it is all there is.
    let mute_mix = picked.iter().any(|p| p.role != AudioRole::Mix);
    let tracks = ensure_tracks(work, picked, mute_mix, &mut all, notes)?;

    let p = &*work;
    let video_track = p
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Video)
        .map(|t| t.id);
    let mut next = p.next_id;
    let mut alloc = || {
        let id = next;
        next += 1;
        id
    };
    let (asset_id, new_asset) = match &existing {
        Some(a) => (a.id, None),
        None => {
            let id = AssetId(alloc());
            let mut asset =
                prepared
                    .probe
                    .to_asset(id, prepared.path.clone(), prepared.key.clone(), roles);
            asset.content_key = Some(prepared.content_key.clone());
            asset.size = Some(prepared.size);
            asset.recorded_start = prepared.recorded_start;
            (id, Some(asset))
        }
    };
    let link = LinkId(alloc());

    let mut clips = Vec::new();
    let mut make = |track: TrackId, stream: Option<u32>| Clip {
        id: ClipId(alloc()),
        track,
        asset: asset_id,
        stream_index: stream,
        source_in: Ns::ZERO,
        duration,
        timeline_start: start,
        gain: 1.0,
        fade_in: Ns::ZERO,
        fade_out: Ns::ZERO,
        link_group: Some(link),
        label: None,
        content: vodsmith_core::model::ClipContent::Media,
        speed: Default::default(),
        speed_audio: Default::default(),
        jl: Default::default(),
    };
    if has_video && let Some(t) = video_track {
        clips.push(make(t, None));
    }
    for (pk, track) in picked.iter().zip(&tracks) {
        clips.push(make(*track, Some(pk.stream)));
    }
    let ids: Vec<ClipId> = clips.iter().map(|c| c.id).collect();
    let link_group = if clips.len() > 1 {
        Some(link)
    } else {
        for c in &mut clips {
            c.link_group = None;
        }
        None
    };

    if let Some(asset) = new_asset {
        let cmd = EditCommand::AddAsset { asset };
        cmd.clone().apply(work).map_err(SessionError::from)?;
        all.push(cmd);
    }
    let cmd = EditCommand::InsertClips { clips };
    cmd.clone().apply(work).map_err(SessionError::from)?;
    all.push(cmd);
    Ok((asset_id, existing.is_none(), link_group, ids, all))
}

/// What [`add_missing_streams`] did.
#[derive(Debug, Clone)]
pub struct StreamsAdded {
    pub asset: AssetId,
    pub key: String,
    pub path: PathBuf,
    pub clips: Vec<ClipId>,
    /// Audio streams that now have clips (waveform targets).
    pub streams: Vec<u32>,
    /// Names of the tracks that were created.
    pub new_tracks: Vec<String>,
    pub notes: Vec<String>,
    pub revision: u64,
}

/// For a recording already on the timeline: places every audio stream with a
/// role other than `Unused` that has no clip yet, next to each video clip of
/// the asset (same timeline position and source range, same link group). One
/// undo step. Errors with [`IngestError::NothingMissing`] when all are there.
pub fn add_missing_streams(
    session: &mut ProjectSession,
    asset_id: AssetId,
    author: Author,
) -> Result<StreamsAdded, IngestError> {
    let group = session.begin_group(author, "Add all audio streams");
    let result = add_missing_streams_in(session, asset_id, author);
    session.end_group(group);
    result
}

/// One asset's outcome in [`add_missing_streams_multi`]: what was added, or
/// why nothing was.
pub type MissingResult = Result<StreamsAdded, String>;

/// Like [`add_missing_streams`] for several assets in one undo step. Each
/// asset gets its own result: `Err(message)` when it has nothing missing.
/// Any other error stops the run (what was added before stays, in the same
/// undo step).
pub fn add_missing_streams_multi(
    session: &mut ProjectSession,
    assets: &[AssetId],
    author: Author,
) -> Result<Vec<(AssetId, MissingResult)>, IngestError> {
    let group = session.begin_group(author, "Add all audio streams");
    let mut out = Vec::new();
    let mut failed = None;
    for &id in assets {
        match add_missing_streams_in(session, id, author) {
            Ok(added) => out.push((id, Ok(added))),
            Err(IngestError::NothingMissing(msg)) => out.push((id, Err(msg))),
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    session.end_group(group);
    match failed {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

fn add_missing_streams_in(
    session: &mut ProjectSession,
    asset_id: AssetId,
    author: Author,
) -> Result<StreamsAdded, IngestError> {
    let mut work = session.project().clone();
    let asset = work
        .asset(asset_id)
        .cloned()
        .ok_or(IngestError::UnknownAsset(asset_id))?;
    let name = asset
        .path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let picked = pick(
        asset
            .audio
            .iter()
            .map(|a| (a.index, a.title.clone(), a.role)),
        None,
    );

    let anchors = anchors_of(&work, &asset);

    let mut all = Vec::new();
    let mut notes = Vec::new();
    let mute_mix = picked.iter().any(|p| p.role != AudioRole::Mix);
    let tracks = ensure_tracks(&mut work, &picked, mute_mix, &mut all, &mut notes)?;
    let created_names: Vec<String> = all
        .iter()
        .filter_map(|c| match c {
            EditCommand::AddTrack { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();

    let mut new_clips: Vec<ClipId> = Vec::new();
    let mut streams: Vec<u32> = Vec::new();
    let mut skipped_overlap = 0usize;
    for anchor in &anchors {
        let fresh = missing_clips_at(
            &work,
            asset_id,
            anchor,
            &picked,
            &tracks,
            &mut streams,
            &mut skipped_overlap,
        );
        if fresh.is_empty() {
            continue;
        }
        let ids: Vec<ClipId> = fresh.iter().map(|c| c.id).collect();
        new_clips.extend(&ids);
        let cmd = EditCommand::InsertClips { clips: fresh };
        cmd.clone().apply(&mut work).map_err(SessionError::from)?;
        all.push(cmd);
        if anchor.link_group.is_none() {
            let mut link_ids = vec![anchor.id];
            link_ids.extend(ids);
            let cmd = EditCommand::Link { ids: link_ids };
            cmd.clone().apply(&mut work).map_err(SessionError::from)?;
            all.push(cmd);
        }
    }
    if skipped_overlap > 0 {
        notes.push(format!(
            "{skipped_overlap} audio clip(s) not added: another clip is already on that track at that time"
        ));
    }
    if new_clips.is_empty() {
        return Err(IngestError::NothingMissing(if anchors.is_empty() {
            format!("{name}: no clip of this recording is on the timeline")
        } else if picked.is_empty() {
            format!("{name}: every audio stream is set to unused")
        } else {
            format!("{name}: every audio stream already has a clip on the timeline")
        }));
    }

    let out = session.execute(EditCommand::Batch { commands: all }, author, None, None)?;
    streams.sort_unstable();
    Ok(StreamsAdded {
        asset: asset_id,
        key: asset.cache_key,
        path: asset.path,
        clips: new_clips,
        streams,
        new_tracks: created_names,
        notes,
        revision: out.revision,
    })
}

/// One anchor per place the recording `asset` is on the timeline: its video
/// clips or, for an audio-only file, one clip per distinct span; in timeline
/// order.
fn anchors_of(work: &Project, asset: &Asset) -> Vec<Clip> {
    let mut anchors: Vec<Clip> = work
        .clips
        .iter()
        .filter(|c| c.asset == asset.id && !c.is_title() && c.stream_index.is_none())
        .cloned()
        .collect();
    if asset.video.is_none() {
        for c in work.clips.iter().filter(|c| c.asset == asset.id) {
            let span = (c.timeline_start, c.source_in, c.duration);
            if !anchors
                .iter()
                .any(|a| (a.timeline_start, a.source_in, a.duration) == span)
            {
                anchors.push(c.clone());
            }
        }
    }
    anchors.sort_by_key(|c| c.timeline_start);
    anchors
}

/// The clips of the `picked` streams missing at `anchor` (same span and
/// link group), with fresh ids from `work.next_id`. A stream that already
/// has its clip there is left out; one whose track is taken at that time is
/// counted in `skipped_overlap`. The streams that get a clip are added to
/// `streams`.
fn missing_clips_at(
    work: &Project,
    asset_id: AssetId,
    anchor: &Clip,
    picked: &[Picked],
    tracks: &[TrackId],
    streams: &mut Vec<u32>,
    skipped_overlap: &mut usize,
) -> Vec<Clip> {
    let mut next = work.next_id;
    let mut fresh: Vec<Clip> = Vec::new();
    for (pk, track) in picked.iter().zip(tracks) {
        let span_matches = |c: &Clip| {
            c.asset == asset_id
                && c.stream_index == Some(pk.stream)
                && c.timeline_start == anchor.timeline_start
                && c.source_in == anchor.source_in
                && c.duration == anchor.duration
        };
        if work.clips.iter().any(span_matches) {
            continue;
        }
        let end = anchor.timeline_start + anchor.duration;
        if work.clips.iter().any(|c| {
            c.track == *track && c.timeline_start < end && c.timeline_end() > anchor.timeline_start
        }) {
            *skipped_overlap += 1;
            continue;
        }
        let id = ClipId(next);
        next += 1;
        fresh.push(Clip {
            id,
            track: *track,
            asset: asset_id,
            stream_index: Some(pk.stream),
            source_in: anchor.source_in,
            duration: anchor.duration,
            timeline_start: anchor.timeline_start,
            gain: 1.0,
            fade_in: Ns::ZERO,
            fade_out: Ns::ZERO,
            link_group: anchor.link_group,
            label: None,
            content: vodsmith_core::model::ClipContent::Media,
            speed: Default::default(),
            speed_audio: Default::default(),
            jl: Default::default(),
        });
        if !streams.contains(&pk.stream) {
            streams.push(pk.stream);
        }
    }
    fresh
}

/// Why derived jobs did not all finish.
#[derive(Debug, Clone, Default)]
pub struct DerivedReport {
    /// The audio proxy job (WAVs); waveforms depend on it alone.
    pub audio: Option<JobId>,
    /// The video proxy job.
    pub proxy: Option<JobId>,
    pub waveforms: Vec<JobId>,
    /// Failed or cancelled jobs, as text.
    pub failures: Vec<String>,
}

/// Queues the audio and video proxy jobs for `ingested` side by side and, as
/// soon as the audio job is done (not waiting for the video), one waveform job
/// per used audio stream. Returns a handle that resolves when all of them have
/// finished; watch [`JobQueue::subscribe`] for progress (jobs of this asset
/// have `asset == ingested.key`). See [`spawn_derived`] to also learn when the
/// audio is ready.
pub fn spawn_derived_jobs(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    ingested: &Ingested,
) -> tokio::task::JoinHandle<DerivedReport> {
    spawn_derived(queue, handle, db, session, ingested).all
}

/// Like [`spawn_derived_jobs`] with `rebuild`: build the video proxy again in
/// the project's `proxy_codec` even when one exists (`vodsmith proxies
/// --rebuild`). Without it an existing proxy, MJPEG or not, is kept.
pub fn spawn_derived_jobs_rebuild(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    ingested: &Ingested,
    rebuild: bool,
) -> tokio::task::JoinHandle<DerivedReport> {
    spawn_jobs(
        queue,
        handle,
        db,
        session,
        JobSource {
            key: ingested.key.clone(),
            src: ingested.path.clone(),
            streams: ingested.waveform_streams.clone(),
            probe: Some(ingested.probe.clone()),
        },
        rebuild,
    )
    .all
}

/// The jobs [`spawn_derived`] started.
pub struct Derived {
    /// Resolves with `Ok` once the audio proxy exists (jobs that need only
    /// the WAVs, like transcription, can start then), or why it will not.
    pub audio: tokio::sync::oneshot::Receiver<Result<(), String>>,
    /// Resolves when every job has finished.
    pub all: tokio::task::JoinHandle<DerivedReport>,
}

/// Like [`spawn_derived_jobs`], also reporting when the audio is ready.
pub fn spawn_derived(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    ingested: &Ingested,
) -> Derived {
    spawn_jobs(
        queue,
        handle,
        db,
        session,
        JobSource {
            key: ingested.key.clone(),
            src: ingested.path.clone(),
            streams: ingested.waveform_streams.clone(),
            probe: Some(ingested.probe.clone()),
        },
        false,
    )
}

/// Like [`spawn_derived_jobs`] for streams added to a recording already in the
/// project (the proxy and the waveforms that exist are skipped, so only the
/// missing ones are built).
pub fn spawn_stream_jobs(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    added: &StreamsAdded,
) -> tokio::task::JoinHandle<DerivedReport> {
    spawn_jobs(
        queue,
        handle,
        db,
        session,
        JobSource {
            key: added.key.clone(),
            src: added.path.clone(),
            streams: added.streams.clone(),
            probe: None,
        },
        false,
    )
    .all
}

/// A file on the timeline whose editing copies are missing although its
/// original is there: the audio WAVs its audio clips play (preview and
/// render take audio only from them, decision 0003) or its video proxy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingMedia {
    pub key: String,
    pub path: PathBuf,
    /// The audio streams its clips use.
    pub streams: Vec<u32>,
    /// Whether an audio WAV is missing (not only the video proxy).
    pub audio: bool,
}

/// The files of `project` whose editing copies are missing (see
/// [`MissingMedia`]). Offline files are left out: they are relinked first.
pub fn missing_media(project: &Project, paths: &ProjectPaths) -> Vec<MissingMedia> {
    let mut out = Vec::new();
    for a in &project.assets {
        let clips: Vec<_> = project
            .clips
            .iter()
            .filter(|c| c.asset == a.id && !c.is_title())
            .collect();
        if clips.is_empty() || !a.path.is_file() {
            continue;
        }
        let streams = audio_streams(project, &clips);
        let dir = crate::proxy::proxy_dir(paths, &a.cache_key);
        let audio = streams
            .iter()
            .any(|n| !dir.join(format!("audio_{n}.wav")).is_file());
        let video = a.video.is_some() && vodsmith_core::io::find_video_proxy(&dir).is_none();
        if audio || video {
            out.push(MissingMedia {
                key: a.cache_key.clone(),
                path: a.path.clone(),
                streams,
                audio,
            });
        }
    }
    out
}

/// The audio streams `clips` (of one recording) play.
fn audio_streams(project: &Project, clips: &[&vodsmith_core::model::Clip]) -> Vec<u32> {
    let mut streams: Vec<u32> = clips
        .iter()
        .filter(|c| {
            project
                .track(c.track)
                .is_some_and(|t| t.kind == TrackKind::Audio)
        })
        .filter_map(|c| c.stream_index)
        .collect();
    streams.sort_unstable();
    streams.dedup();
    streams
}

/// The files of `project` whose audio WAVs are all in place but a waveform
/// of one of them is missing or stops short of its WAV
/// ([`crate::waveform::is_short`]). [`spawn_missing`] queues their waveforms
/// again (the proxy jobs are skipped: they are cached). Offline files are
/// left out, as in [`missing_media`].
pub fn waveform_gaps(project: &Project, paths: &ProjectPaths, db: &CacheDb) -> Vec<MissingMedia> {
    let mut out = Vec::new();
    for a in &project.assets {
        let clips: Vec<_> = project
            .clips
            .iter()
            .filter(|c| c.asset == a.id && !c.is_title())
            .collect();
        if clips.is_empty() || !a.path.is_file() {
            continue;
        }
        let streams = audio_streams(project, &clips);
        let dir = crate::proxy::proxy_dir(paths, &a.cache_key);
        let gap = streams.iter().any(|&n| {
            let wav = crate::proxy::audio_path(&dir, n);
            wav.is_file()
                && (!db.has_ready(
                    &a.cache_key,
                    ArtifactKind::Waveform,
                    &crate::waveform::waveform_params_hash(n, crate::waveform::LEVELS[0]),
                ) || crate::waveform::is_short(db, &a.cache_key, n, &wav))
        });
        if gap {
            out.push(MissingMedia {
                key: a.cache_key.clone(),
                path: a.path.clone(),
                streams,
                audio: false,
            });
        }
    }
    out
}

/// Queues the proxy and waveform jobs of every file [`missing_media`] finds
/// that has no job queued or running yet (a project edited outside the
/// editor, e.g. an outro's footage and music placed from its page). Returns
/// how many files got jobs.
pub fn spawn_missing(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
) -> usize {
    spawn_missing_tasks(queue, handle, db, session).len()
}

/// [`spawn_missing`], returning each file's task. The jobs are submitted
/// from those tasks, the waveforms only after the audio copy is done, so a
/// caller that waits for the work must wait for the tasks, not only for the
/// jobs queued so far.
pub fn spawn_missing_tasks(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
) -> Vec<tokio::task::JoinHandle<DerivedReport>> {
    let busy: Vec<String> = queue
        .statuses()
        .into_iter()
        .filter(|s| matches!(s.state, JobState::Queued | JobState::Running))
        .map(|s| s.asset)
        .collect();
    let mut tasks = Vec::new();
    let mut todo = missing_media(session.project(), session.paths());
    for g in waveform_gaps(session.project(), session.paths(), db) {
        if !todo.iter().any(|m| m.key == g.key) {
            todo.push(g);
        }
    }
    for m in todo {
        if busy.contains(&m.key) {
            continue;
        }
        tasks.push(
            spawn_jobs(
                queue,
                handle,
                db,
                session,
                JobSource {
                    key: m.key,
                    src: m.path,
                    streams: m.streams,
                    probe: None,
                },
                false,
            )
            .all,
        );
    }
    tasks
}

/// Makes sure the audio proxy of one recording exists, building only that half
/// (no video). `Err` says why it could not be built.
pub async fn ensure_audio(
    queue: &JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    key: &str,
    src: &Path,
) -> Result<(), String> {
    let id = queue.submit(AudioProxyJob {
        src: src.to_owned(),
        key: key.to_owned(),
        paths: paths.clone(),
        db: db.clone(),
        source_size: None,
    });
    let state = queue.wait(id).await.map(|s| s.state);
    match state {
        Some(JobState::Done | JobState::Skipped) => Ok(()),
        other => Err(format!("audio: {}", describe_state(other.as_ref()))),
    }
}

/// The recording [`spawn_jobs`] builds editing copies of: its cache key,
/// its file, the audio streams that get waveforms and, for a new
/// recording, its probe (cached alongside).
struct JobSource {
    key: String,
    src: PathBuf,
    streams: Vec<u32>,
    probe: Option<ProbeResult>,
}

fn spawn_jobs(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    source: JobSource,
    rebuild: bool,
) -> Derived {
    let JobSource {
        key,
        src,
        streams,
        probe,
    } = source;
    let codec = session.project().settings.proxy_codec;
    let queue = queue.clone();
    let db = db.clone();
    let paths = session.paths().clone();
    let (audio_tx, audio_rx) = tokio::sync::oneshot::channel();
    let all = handle.spawn(async move {
        let mut report = DerivedReport::default();
        if let Some(probe) = &probe
            && let Err(e) = db.put_asset(&key, &src, probe)
        {
            tracing::debug!("could not cache probe data: {e}");
        }
        let source_size = probe
            .as_ref()
            .and_then(|p| p.video.as_ref())
            .map(|v| (v.width, v.height));
        // Both halves are queued at once: the audio job takes a CPU slot, the
        // video job the GPU slot.
        let audio = queue.submit(AudioProxyJob {
            src: src.clone(),
            key: key.clone(),
            paths: paths.clone(),
            db: db.clone(),
            source_size,
        });
        let video = queue.submit(ProxyJob {
            src,
            key: key.clone(),
            paths: paths.clone(),
            db: db.clone(),
            source_size,
            codec,
            rebuild,
        });
        report.audio = Some(audio);
        report.proxy = Some(video);

        let audio_state = queue.wait(audio).await.map(|s| s.state);
        let audio_ok = matches!(audio_state, Some(JobState::Done | JobState::Skipped));
        if audio_ok {
            let _ = audio_tx.send(Ok(()));
            let ids: Vec<JobId> = streams
                .iter()
                .map(|s| queue.submit(WaveformJob::new(&paths, db.clone(), &key, *s)))
                .collect();
            report.waveforms = ids.clone();
            for (id, stream) in ids.iter().zip(&streams) {
                let state = queue.wait(*id).await.map(|s| s.state);
                if !matches!(state, Some(JobState::Done | JobState::Skipped)) {
                    report.failures.push(format!(
                        "waveform (stream {stream}): {}",
                        describe_state(state.as_ref())
                    ));
                }
            }
        } else {
            let why = format!("audio: {}", describe_state(audio_state.as_ref()));
            let _ = audio_tx.send(Err(why.clone()));
            report.failures.push(why);
        }
        let video_state = queue.wait(video).await.map(|s| s.state);
        if !matches!(video_state, Some(JobState::Done | JobState::Skipped)) {
            report.failures.push(format!(
                "video proxy: {}",
                describe_state(video_state.as_ref())
            ));
        }
        report
    });
    Derived {
        audio: audio_rx,
        all,
    }
}

fn describe_state(s: Option<&JobState>) -> String {
    match s {
        Some(JobState::Failed(m)) => format!("failed: {m}"),
        Some(JobState::Cancelled) => "cancelled".into(),
        Some(other) => format!("{other:?}"),
        None => "status lost".into(),
    }
}

/// Human label for a job kind in progress displays.
pub fn kind_label(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Audio => "audio",
        JobKind::Proxy => "video proxy",
        JobKind::Waveform => "waveform",
        JobKind::Transcript => "transcript",
        JobKind::VoiceOver => "voice-over",
        JobKind::Silence => "silence",
        JobKind::Events => "events",
        JobKind::Scene => "scenes",
        JobKind::Activity => "activity",
        JobKind::DeadAir => "dead air",
        JobKind::Sounds => "sounds",
        JobKind::Short => "short",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gain_presets::GainSettings;
    use vodsmith_core::model::ProjectSettings;
    use vodsmith_core::time::FrameRate;

    fn picked(role: AudioRole, stream: u32) -> Picked {
        Picked {
            stream,
            role,
            ordinal: 0,
            title: None,
        }
    }

    fn gains_after(settings: &GainSettings) -> Vec<(String, f64)> {
        tracks_after(settings)
            .into_iter()
            .map(|(r, g, _)| (r, g))
            .collect()
    }

    /// Each new audio track: role, gain, muted.
    fn tracks_after(settings: &GainSettings) -> Vec<(String, f64, bool)> {
        let mut work = Project::new(ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080));
        let streams = [
            picked(AudioRole::Mic, 0),
            picked(AudioRole::Game, 1),
            picked(AudioRole::Music, 2),
            picked(AudioRole::Other, 3),
        ];
        let (mut all, mut notes) = (Vec::new(), Vec::new());
        ensure_tracks_with(&mut work, &streams, false, settings, &mut all, &mut notes).unwrap();
        work.tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Audio)
            .map(|t| (format!("{:?}", t.role.unwrap()), t.gain, t.muted))
            .collect()
    }

    /// The built-in defaults: Mic +1 dB, Game and Music at -45 %, Discord
    /// (Other) muted; the rest as recorded.
    #[test]
    fn a_role_that_starts_muted_gets_a_muted_track() {
        let unset = tracks_after(&GainSettings::in_memory());
        assert!(unset.iter().all(|(_, _, m)| !m), "{unset:?}");

        let mut s = GainSettings::in_memory();
        s.set_kdenlive_role_defaults().unwrap();
        s.set_role_gain(AudioRole::Game, Some(0.55)).unwrap();
        s.set_role_muted(AudioRole::Other, true).unwrap();
        let t = tracks_after(&s);
        let of = |n: &str| t.iter().find(|(name, ..)| name == n).unwrap().clone();
        assert!(of("Other").2, "{t:?}");
        assert!(!of("Mic").2 && !of("Game").2 && !of("Music").2, "{t:?}");
        assert_eq!(of("Game").1, 0.55);
        assert_eq!(of("Music").1, 0.55);
        assert!((20.0 * of("Mic").1.log10() - 1.0).abs() < 1e-9);
    }

    /// With the role defaults a new Music track is at -45 % and Mic
    /// at +1 dB; without them every track starts at unity.
    #[test]
    fn new_tracks_start_at_their_role_default_gain() {
        let unset = gains_after(&GainSettings::in_memory());
        assert!(unset.iter().all(|(_, g)| *g == 1.0), "{unset:?}");

        let mut s = GainSettings::in_memory();
        s.set_kdenlive_role_defaults().unwrap();
        let g = gains_after(&s);
        let of = |n: &str| g.iter().find(|(name, _)| name == n).unwrap().1;
        assert!((20.0 * of("Mic").log10() - 1.0).abs() < 1e-9);
        assert_eq!(of("Game"), 1.0);
        assert_eq!(of("Music"), 0.55);
    }
}
