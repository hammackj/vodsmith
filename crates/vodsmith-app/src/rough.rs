//! The rough-cut pipeline shared by `vodsmith roughcut` and the editor's
//! "Generate rough cut" button.
//!
//! Three steps, split so that each caller can drive them its own way: queue
//! the analyses the scorer needs ([`submit_analysis`]; the job queue skips
//! cached ones), wait for them ([`wait_all`]), then score the cached results
//! into candidate cuts ([`score`]). Planning and applying the proposal is
//! `vodsmith_core::roughcut::plan_rough_cut`, executed by the caller.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{
    Asset, AssetId, AudioRole, ClipId, NewSuggestedCut, Project, SourceRange, TrackKind,
};
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::activity::ActivityJob;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::dead_air::{self, DeadAirParams};
use vodsmith_media::jobs::{JobId, JobQueue, JobState};
use vodsmith_media::logevents::{EventsJob, MappedEvent, anchor_for_asset, events_params_hash};
use vodsmith_media::proxy::{audio_path, proxy_dir, video_path};
use vodsmith_media::settings::AnalysisSettings;
use vodsmith_media::silence::SilenceJob;
use vodsmith_media::sounds::{SoundCue, Sounds, SoundsJob};

/// The shortest piece of a dead-air cut left between two kept sounds.
pub const MIN_PIECE: Ns = Ns(1_000_000_000);

/// A queued analysis job and a human description of it.
pub type Submitted = (JobId, String);

/// Scoring parameters from the project's settings, with the threshold (0 to
/// 1) and shortest cut (seconds) optionally overridden for one run.
pub fn params(
    settings: &AnalysisSettings,
    threshold: Option<f32>,
    min_cut_secs: Option<f64>,
) -> DeadAirParams {
    let mut p = settings.dead_air_params();
    if let Some(t) = threshold {
        p.threshold = t;
    }
    if let Some(m) = min_cut_secs {
        p.min_cut = Ns::from_secs_f64(m);
    }
    p
}

fn stream_with(asset: &Asset, role: AudioRole) -> Option<u32> {
    asset.audio.iter().find(|a| a.role == role).map(|a| a.index)
}

/// Cached events of every log attached to `asset`, mapped to source time.
/// `None` when no log applies (or none could be read): the signal is skipped.
fn cached_events(
    project: &Project,
    db: &CacheDb,
    asset: &Asset,
    warnings: &mut Vec<String>,
) -> Option<Vec<MappedEvent>> {
    let mut all: Option<Vec<MappedEvent>> = None;
    for log in project
        .logs
        .iter()
        .filter(|l| l.applies_to.contains(&asset.id))
    {
        let Some(anchor) = anchor_for_asset(asset) else {
            warnings.push(format!(
                "{}: cannot tell when the recording started; log events skipped",
                asset.path.display()
            ));
            continue;
        };
        let loaded = events_params_hash(&log.parser_id, &log.path, anchor)
            .and_then(|h| {
                vodsmith_media::logevents::load_events(
                    db,
                    &asset.cache_key,
                    &h,
                    log.offset_ns,
                    asset.duration,
                )
            })
            .unwrap_or_else(|e| {
                warnings.push(format!("log {}: {e}", log.path.display()));
                None
            });
        match loaded {
            Some(ev) => all.get_or_insert_with(Vec::new).extend(ev),
            None => warnings.push(format!(
                "log {}: events not cached; skipped",
                log.path.display()
            )),
        }
    }
    all
}

pub use vodsmith_media::sounds::{asset_clips as sound_clips, asset_hits as sound_hits};

/// The edits that put the game's voice-over first (the rough cut's
/// "voice-over" option, `vodsmith voiceover boost --first`): the voice-over
/// of every recording in `found` (where the mic is quiet and every line),
/// a boost that also goes over the mic on the Game-role track (or the one
/// it has, turned to go over the mic) and a duck under the voice-over on
/// the Mic-role track. Empty when no voice-over was found or all of it is
/// already there.
pub fn voice_over_first(
    project: &Project,
    found: &vodsmith_media::voiceover::TimelineVoiceOver,
) -> Vec<EditCommand> {
    if found.assets.iter().all(|v| v.full.is_empty()) {
        return Vec::new();
    }
    let mut out: Vec<EditCommand> = found
        .assets
        .iter()
        .filter(|v| {
            let full = if v.full == v.spans {
                &[][..]
            } else {
                &v.full[..]
            };
            project
                .voice_over
                .iter()
                .find(|h| h.asset == v.asset && h.stream == v.stream)
                .map_or(!v.full.is_empty(), |h| h.spans != v.spans || h.full != full)
        })
        .map(|v| EditCommand::SetVoiceOver {
            asset: v.asset,
            stream: v.stream,
            spans: v.spans.clone(),
            full: v.full.clone(),
        })
        .collect();
    out.extend(voice_over_effects(project));
    out
}

/// Keeps the suggested cuts `ids` as the game's voice-over (the review's
/// "Keep as voice-over"): nothing is cut, their range is boosted on the
/// Game track and the mic ducked under it, adding the boost and the duck
/// when the tracks have none. One undo step.
pub fn keep_as_voice_over(project: &Project, ids: Vec<vodsmith_core::model::CutId>) -> EditCommand {
    let effects = voice_over_effects(project);
    let keep = EditCommand::KeepAsVoiceOver { ids };
    if effects.is_empty() {
        keep
    } else {
        EditCommand::Batch {
            commands: std::iter::once(keep).chain(effects).collect(),
        }
    }
}

/// The effects the voice-over needs: a boost that also goes over the mic on
/// the Game-role track (or the one it has, turned to go over the mic) and a
/// duck under the voice-over on the Mic-role track. Empty when both are
/// there (or the tracks have no roles).
pub fn voice_over_effects(project: &Project) -> Vec<EditCommand> {
    use vodsmith_core::ducking::{BoostParams, DuckParams, DuckUnder};
    use vodsmith_core::model::{EffectOwner, EffectParams};
    let mut out = Vec::new();
    let track = |role| {
        project
            .tracks
            .iter()
            .find(|t| t.kind == TrackKind::Audio && t.role == Some(role))
            .map(|t| t.id)
    };
    if let Some(game) = track(AudioRole::Game) {
        let boost = project
            .effects_of(EffectOwner::Track(game))
            .into_iter()
            .find_map(|e| match e.params {
                EffectParams::Boost(b) => Some((e.id, b)),
                _ => None,
            });
        match boost {
            Some((_, b)) if b.over_mic => {}
            Some((id, b)) => out.push(EditCommand::EditEffect {
                id,
                enabled: None,
                params: Some(EffectParams::Boost(BoostParams {
                    over_mic: true,
                    ..b
                })),
            }),
            None => out.push(EditCommand::AddEffect {
                owner: EffectOwner::Track(game),
                params: EffectParams::Boost(BoostParams {
                    over_mic: true,
                    ..BoostParams::DEFAULT
                }),
                index: None,
            }),
        }
    }
    if let Some(mic) = track(AudioRole::Mic) {
        let ducked = project
            .effects_of(EffectOwner::Track(mic))
            .into_iter()
            .any(|e| matches!(e.params, EffectParams::Duck(d) if d.under == DuckUnder::VoiceOver));
        if !ducked {
            out.push(EditCommand::AddEffect {
                owner: EffectOwner::Track(mic),
                params: EffectParams::Duck(DuckParams::UNDER_VOICE_OVER),
                index: None,
            });
        }
    }
    out
}

/// `cmd` followed by `extra`, as one undo step.
pub fn and_then(cmd: Option<EditCommand>, mut extra: Vec<EditCommand>) -> Option<EditCommand> {
    match (cmd, extra.len()) {
        (cmd, 0) => cmd,
        (None, 1) => extra.pop(),
        (None, _) => Some(EditCommand::Batch { commands: extra }),
        (Some(c), _) => {
            extra.insert(0, c);
            Some(EditCommand::Batch { commands: extra })
        }
    }
}

/// Learns sound `id` from stream `stream` of `asset` at source time `src`
/// (moved to where the sound starts when `snap`), into the user's sound cues.
/// `sounds_path` is the list (`Sounds::default_path`). Returns the cue and
/// the source time it was learned from.
#[allow(clippy::too_many_arguments)]
pub fn learn_sound(
    sounds_path: &std::path::Path,
    paths: &ProjectPaths,
    asset: &Asset,
    stream: u32,
    src: Ns,
    id: &str,
    label: Option<&str>,
    len: Ns,
    snap: bool,
) -> std::result::Result<(SoundCue, Ns), String> {
    let role = asset
        .audio
        .iter()
        .find(|a| a.index == stream)
        .map(|a| a.role)
        .ok_or("the recording has no such audio track")?;
    let wav = audio_path(&proxy_dir(paths, &asset.cache_key), stream);
    if !wav.is_file() {
        return Err(format!("{}: no audio proxy yet", asset.path.display()));
    }
    let start = if snap {
        vodsmith_media::sounds::find_onset(&wav, src).map_err(|e| e.to_string())?
    } else {
        src
    };
    let mut sounds = Sounds::load(sounds_path).map_err(|e| e.to_string())?;
    let from = format!(
        "{} at {}",
        asset.path.file_name().unwrap_or_default().to_string_lossy(),
        start.to_clock()
    );
    let cue = vodsmith_media::sounds::learn(
        &mut sounds,
        vodsmith_media::sounds::Learn {
            id,
            label,
            role,
            wav: &wav,
            start,
            len,
            learned_from: from,
        },
    )
    .map_err(|e| e.to_string())?;
    Ok((cue, start))
}

/// Which analyses to queue.
#[derive(Clone, Copy, Debug)]
pub struct Parts {
    pub silence: bool,
    pub activity: bool,
    pub events: bool,
}

impl Parts {
    pub const ALL: Parts = Parts {
        silence: true,
        activity: true,
        events: true,
    };
    pub const SILENCE: Parts = Parts {
        silence: true,
        activity: false,
        events: false,
    };
    pub const ACTIVITY: Parts = Parts {
        silence: false,
        activity: true,
        events: false,
    };
    pub const EVENTS: Parts = Parts {
        silence: false,
        activity: false,
        events: true,
    };
}

/// Queues the silence, activity and game-event jobs every recording still
/// needs. Recordings without a proxy are skipped with a warning.
pub fn submit_analysis(
    queue: &JobQueue,
    paths: &ProjectPaths,
    db: &CacheDb,
    project: &Project,
    settings: &AnalysisSettings,
    warnings: &mut Vec<String>,
) -> Vec<Submitted> {
    submit_parts(
        queue,
        paths,
        db,
        project,
        settings,
        Parts::ALL,
        false,
        warnings,
    )
}

/// [`submit_analysis`] for some of the analyses; with `force` they run again
/// even when cached (the editor's "Re-run").
#[allow(clippy::too_many_arguments)]
pub fn submit_parts(
    queue: &JobQueue,
    paths: &ProjectPaths,
    db: &CacheDb,
    project: &Project,
    settings: &AnalysisSettings,
    parts: Parts,
    force: bool,
    warnings: &mut Vec<String>,
) -> Vec<Submitted> {
    fn go(queue: &JobQueue, force: bool, job: impl vodsmith_media::jobs::Job + 'static) -> JobId {
        if force {
            queue.submit_forced(job)
        } else {
            queue.submit(job)
        }
    }
    let mut jobs = Vec::new();
    // "Voice-over first" transcribes the Game streams too (whisper builds).
    let voice_model = match (parts.silence && settings.rough_voice_over).then(|| {
        if !vodsmith_media::transcribing::BUILT_IN {
            return Err(vodsmith_media::transcribing::NOT_BUILT_IN.to_string());
        }
        vodsmith_media::transcribing::pick_model(paths, None).map_err(|e| e.to_string())
    }) {
        Some(Ok(m)) => Some(m),
        Some(Err(e)) => {
            warnings.push(format!("voice-over not looked for: {e}"));
            None
        }
        None => None,
    };
    let sounds = if parts.silence {
        Sounds::load_default()
    } else {
        Sounds::default()
    };
    for a in &project.assets {
        let name = a.path.display().to_string();
        // The halves are separate jobs: silence needs only the WAVs, activity
        // only the video.
        let dir = proxy_dir(paths, &a.cache_key);
        let has_audio = audio_path(&dir, 0).is_file();
        let has_video = video_path(&dir).is_file();
        if !has_audio && !has_video {
            warnings.push(format!(
                "{name}: no proxy yet (build it with `vodsmith proxies`); skipped"
            ));
            continue;
        }
        for (role, params) in [
            (AudioRole::Mic, settings.mic_params()),
            (AudioRole::Game, settings.game_params()),
        ] {
            if let Some(stream) = stream_with(a, role)
                && has_audio
                && parts.silence
            {
                let id = go(
                    queue,
                    force,
                    SilenceJob::new(paths, db.clone(), &a.cache_key, stream, params),
                );
                jobs.push((id, format!("{name} silence (stream {stream})")));
            }
        }
        if has_audio && parts.silence {
            for (role, stream, clips) in sound_clips(&sounds, a) {
                let id = go(
                    queue,
                    force,
                    SoundsJob::new(paths, db.clone(), &a.cache_key, stream, role, clips),
                );
                jobs.push((id, format!("{name} sounds (stream {stream})")));
            }
        }
        if let Some(model) = &voice_model
            && has_audio
            && vodsmith_media::voiceover::game_wav(paths, a).is_some_and(|w| w.is_file())
        {
            match vodsmith_media::voiceover::submit(queue, db, paths, a, model, force) {
                Ok(Some(id)) => jobs.push((id, format!("{name} voice-over"))),
                Ok(None) => {}
                Err(e) => warnings.push(format!("{name}: voice-over: {e}")),
            }
        }
        if parts.activity && a.video.is_some() && has_video {
            let id = go(
                queue,
                force,
                ActivityJob::new(paths, db.clone(), &a.cache_key, settings.activity_params()),
            );
            jobs.push((id, format!("{name} activity")));
        }
        for log in project
            .logs
            .iter()
            .filter(|l| parts.events && l.applies_to.contains(&a.id))
        {
            if let Some(anchor) = anchor_for_asset(a) {
                let id = go(
                    queue,
                    force,
                    EventsJob::new(
                        db.clone(),
                        &a.cache_key,
                        &log.path,
                        &log.parser_id,
                        anchor,
                        a.duration,
                    ),
                );
                jobs.push((id, format!("{name} events")));
            }
        }
    }
    jobs
}

/// Waits for the jobs one by one; `on_start` is called before each wait with
/// its description, `on_finish(description, cached)` after it. Failures and cancellations become warnings.
pub async fn wait_all(
    queue: &JobQueue,
    jobs: Vec<Submitted>,
    warnings: &mut Vec<String>,
    mut on_start: impl FnMut(usize, usize, &str),
    mut on_finish: impl FnMut(&str, bool),
) {
    let total = jobs.len();
    for (n, (id, what)) in jobs.into_iter().enumerate() {
        on_start(n, total, &what);
        loop {
            match queue.wait(id).await.map(|st| st.state) {
                Some(JobState::Done) => {
                    on_finish(&what, false);
                    break;
                }
                Some(JobState::Skipped) => {
                    on_finish(&what, true);
                    break;
                }
                Some(JobState::Failed(m)) => {
                    warnings.push(format!("{what}: {m}"));
                    break;
                }
                Some(JobState::Cancelled) | None => {
                    warnings.push(format!("{what}: cancelled"));
                    break;
                }
                Some(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }
}

/// The cached dead-air signals of `a` and the source spans its learned
/// sounds keep (see [`sound_hits`]).
fn asset_signals(
    project: &Project,
    db: &CacheDb,
    settings: &AnalysisSettings,
    sounds: &Sounds,
    a: &Asset,
    warnings: &mut Vec<String>,
) -> Result<Signals> {
    let keeps: Vec<(Ns, Ns)> = sound_hits(db, sounds, a)
        .iter()
        .map(|(c, h)| c.keep(h.at, a.duration))
        .collect();
    let src = settings.sources(
        stream_with(a, AudioRole::Mic),
        stream_with(a, AudioRole::Game),
        a.video.is_some(),
    );
    let events = cached_events(project, db, a, warnings);
    let transcript =
        vodsmith_media::transcript::load_any(db, &a.cache_key, &settings.whisper_model);
    let mut inputs = dead_air::load_inputs(
        db,
        &a.cache_key,
        a.duration,
        &src,
        events.as_deref(),
        transcript.as_ref(),
    )?;
    add_voice_over(db, settings, a, &mut inputs);
    Ok((inputs, keeps))
}

/// The game's voice-over (when its transcript is cached) counts as speech:
/// a quest giver talking while the mic is quiet is not dead air.
fn add_voice_over(
    db: &CacheDb,
    settings: &AnalysisSettings,
    a: &Asset,
    inputs: &mut dead_air::DeadAirInputs,
) {
    use vodsmith_media::voiceover;
    let Some(t) = voiceover::load_any(db, &a.cache_key, &settings.whisper_model) else {
        return;
    };
    let mic = inputs.speech.clone().unwrap_or_default();
    let voice = voiceover::spans(&t, &mic, &voiceover::VoiceOverParams::default());
    if voice.is_empty() {
        return;
    }
    let speech = inputs.speech.get_or_insert_with(Vec::new);
    speech.extend(voice);
    speech.sort_by_key(|r| (r.start, r.end));
}

fn around_sound(reason: &str, split: bool) -> String {
    if split {
        format!("{reason} (around a sound)")
    } else {
        reason.to_string()
    }
}

/// Scores the cached analyses of every recording into dead-air cuts, each
/// recording on its own and in its own time.
pub fn score(
    project: &Project,
    db: &CacheDb,
    settings: &AnalysisSettings,
    params: &DeadAirParams,
    warnings: &mut Vec<String>,
) -> Result<Vec<NewSuggestedCut>> {
    let mut candidates = Vec::new();
    let sounds = Sounds::load_default();
    for a in &project.assets {
        let (inputs, keeps) = asset_signals(project, db, settings, &sounds, a, warnings)?;
        if inputs.present() < params.min_signals {
            warnings.push(format!(
                "{}: only {} analysis signal(s) cached; nothing proposed",
                a.path.display(),
                inputs.present()
            ));
        }
        for c in dead_air::candidates(db, &a.cache_key, &inputs, params)? {
            // A ding in dead air stays: the cut goes around it.
            let pieces =
                vodsmith_media::sounds::carve((c.range.start, c.range.end), &keeps, MIN_PIECE);
            let split = pieces.len() != 1 || pieces[0] != (c.range.start, c.range.end);
            for (start, end) in pieces {
                candidates.push(NewSuggestedCut {
                    source: SourceRange {
                        asset: a.id,
                        range: Range::new(start, end),
                    },
                    reason: around_sound(&c.reason, split),
                    confidence: c.confidence,
                });
            }
        }
    }
    Ok(candidates)
}

/// The signals of `i`, each with whether it marks something happening
/// (events, speech) rather than something missing (silence, stillness).
fn slots_mut(i: &mut dead_air::DeadAirInputs) -> [(&mut Option<Vec<Range>>, bool); 6] {
    [
        (&mut i.mic_silent, false),
        (&mut i.game_quiet, false),
        (&mut i.visual_low, false),
        (&mut i.loading, false),
        (&mut i.events, true),
        (&mut i.speech, true),
    ]
}

/// The signals of `i` in [`slots_mut`]'s order.
fn slots(i: &dead_air::DeadAirInputs) -> [&Option<Vec<Range>>; 6] {
    [
        &i.mic_silent,
        &i.game_quiet,
        &i.visual_low,
        &i.loading,
        &i.events,
        &i.speech,
    ]
}

/// A stretch of the timeline where one video clip is what shows.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shown {
    range: Range,
    clip: ClipId,
}

/// The timeline split into the stretches each (topmost) video clip shows,
/// in order; gaps are left out.
fn shown(p: &Project) -> Vec<Shown> {
    let video: Vec<_> = p
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video)
        .map(|t| t.id)
        .collect();
    let fps = p.settings.fps;
    let mut points: Vec<Ns> = p
        .clips
        .iter()
        .filter(|c| video.contains(&c.track))
        .flat_map(|c| [c.timeline_start, c.timeline_end_on(fps)])
        .collect();
    points.sort_unstable();
    points.dedup();
    let mut out: Vec<Shown> = Vec::new();
    for w in points.windows(2) {
        let range = Range::new(w[0], w[1]);
        if range.is_empty() {
            continue;
        }
        let mid = Ns(w[0].0 + (w[1].0 - w[0].0) / 2);
        let Some(c) = video.iter().find_map(|t| p.clip_at(*t, mid)) else {
            continue;
        };
        match out.last_mut() {
            Some(last) if last.clip == c.id && last.range.end == range.start => {
                last.range.end = range.end;
            }
            _ => out.push(Shown { range, clip: c.id }),
        }
    }
    out
}

/// Scores the timeline as it is edited now: the recordings' signals are laid
/// out where their clips show them, so dead air that the cuts brought
/// together (the quiet end of one kept piece and the quiet start of the next)
/// is found as one stretch. Each cut found comes back as its pieces in
/// source time, one per clip it covers, so accepting them all removes the
/// whole stretch. With `pause`, mic pauses at least that long are tightened
/// too (to [`PAUSE_KEEP`] each side), whatever the game and picture do: the
/// short gaps between sentences that are too short to be dead air. Stretches
/// of clips at another speed, and of recordings with no analysis (intro,
/// outro), are never cut.
pub fn score_timeline(
    project: &Project,
    db: &CacheDb,
    settings: &AnalysisSettings,
    params: &DeadAirParams,
    pause: Option<Ns>,
    warnings: &mut Vec<String>,
) -> Result<Vec<NewSuggestedCut>> {
    let sounds = Sounds::load_default();
    let mut per_asset = HashMap::new();
    let mut thin = Vec::new();
    for a in &project.assets {
        let (inputs, keeps) = asset_signals(project, db, settings, &sounds, a, warnings)?;
        if inputs.present() < params.min_signals {
            thin.push(a.id);
            continue;
        }
        per_asset.insert(a.id, (inputs, keeps));
    }
    for id in thin {
        if let Some(a) = project.asset(id) {
            warnings.push(format!(
                "{}: too few analysis signals cached; its clips were not scanned",
                a.path.display()
            ));
        }
    }
    Ok(timeline_cuts(project, &per_asset, params, pause))
}

/// A recording's dead-air signals and the source spans its sounds keep.
type Signals = (dead_air::DeadAirInputs, Vec<(Ns, Ns)>);

/// The pure part of [`score_timeline`]: each analysed recording's signals
/// and sound keeps (source time) in, the cuts in source time out.
fn timeline_cuts(
    project: &Project,
    per_asset: &HashMap<AssetId, Signals>,
    params: &DeadAirParams,
    pause: Option<Ns>,
) -> Vec<NewSuggestedCut> {
    let stretches = shown(project);
    let mut timeline = dead_air::DeadAirInputs {
        duration: project.timeline_duration(),
        ..Default::default()
    };
    let mut keeps: Vec<(Ns, Ns)> = Vec::new();
    // Where cuts may go.
    let mut cuttable: Vec<Shown> = Vec::new();
    for s in &stretches {
        let Some(clip) = project.clips.iter().find(|c| c.id == s.clip) else {
            continue;
        };
        let src = Range::new(
            clip.timeline_to_source(s.range.start),
            clip.timeline_to_source(s.range.end),
        );
        let to_tl = |r: Range| -> Option<Range> {
            let r = r.intersect(src)?;
            let t = clip.source_span_to_timeline(r).intersect(s.range)?;
            Some(t)
        };
        let analysed = per_asset
            .get(&clip.asset)
            .filter(|_| clip.speed.is_normal());
        let Some((inputs, kept)) = analysed else {
            // Not to be cut: "something happens" all through it.
            for (slot, positive) in slots_mut(&mut timeline) {
                if positive {
                    slot.get_or_insert_with(Vec::new).push(s.range);
                }
            }
            continue;
        };
        cuttable.push(*s);
        for ((slot, positive), from) in slots_mut(&mut timeline).into_iter().zip(slots(inputs)) {
            match from {
                Some(v) => slot
                    .get_or_insert_with(Vec::new)
                    .extend(v.iter().filter_map(|r| to_tl(*r))),
                // This recording lacks the signal: an "it happens" signal
                // counts as happening, so others' gaps are not held against it.
                None if positive => slot.get_or_insert_with(Vec::new).push(s.range),
                None => {}
            }
        }
        keeps.extend(
            kept.iter()
                .filter_map(|(a, b)| to_tl(Range::new(*a, *b)))
                .map(|r| (r.start, r.end)),
        );
    }
    let to_source =
        |found: Range, reason: &str, confidence: f32, out: &mut Vec<NewSuggestedCut>| {
            let pieces = vodsmith_media::sounds::carve((found.start, found.end), &keeps, MIN_PIECE);
            let split = pieces.len() != 1 || pieces[0] != (found.start, found.end);
            for (start, end) in pieces {
                let found = Range::new(start, end);
                let parts: Vec<(ClipId, Range)> = cuttable
                    .iter()
                    .filter_map(|s| Some((s.clip, s.range.intersect(found)?)))
                    .collect();
                let across = parts.len() > 1;
                for (id, part) in parts {
                    let Some(clip) = project.clips.iter().find(|c| c.id == id) else {
                        continue;
                    };
                    let mut reason = around_sound(reason, split);
                    if across {
                        reason.push_str(" (across a cut)");
                    }
                    out.push(NewSuggestedCut {
                        source: SourceRange {
                            asset: clip.asset,
                            range: Range::new(
                                clip.timeline_to_source(part.start),
                                clip.timeline_to_source(part.end),
                            ),
                        },
                        reason,
                        confidence,
                    });
                }
            }
        };
    let mut out = Vec::new();
    let dead = dead_air::score_candidates(&timeline, params);
    for c in &dead {
        to_source(c.range, &c.reason, c.confidence, &mut out);
    }
    if let (Some(min), Some(silent)) = (pause, timeline.mic_silent.as_ref()) {
        for p in pauses(silent, min) {
            if !dead.iter().any(|d| d.range.overlaps(p.cut)) {
                let reason = format!("pause {:.1} s", p.len.as_secs_f64());
                to_source(p.cut, &reason, PAUSE_CONFIDENCE, &mut out);
            }
        }
    }
    out
}

/// What is left of a pause on each side when it is tightened.
pub const PAUSE_KEEP: Ns = Ns(300_000_000);
/// Confidence of a pause cut: a pause is certain, but whether it should go
/// is a matter of taste, so it sits under dead air.
const PAUSE_CONFIDENCE: f32 = 0.85;
/// Silences closer than this count as one pause.
const PAUSE_JOIN: Ns = Ns(50_000_000);

/// A mic pause on the timeline and the part of it to cut.
#[derive(Debug, PartialEq)]
struct Pause {
    len: Ns,
    cut: Range,
}

/// The mic pauses (timeline silences, joined across cuts) at least `min`
/// long, each with [`PAUSE_KEEP`] left on both sides.
fn pauses(silent: &[Range], min: Ns) -> Vec<Pause> {
    let mut sorted = silent.to_vec();
    sorted.sort_by_key(|r| r.start);
    let mut joined: Vec<Range> = Vec::new();
    for r in sorted {
        match joined.last_mut() {
            Some(last) if r.start.0 <= last.end.0 + PAUSE_JOIN.0 => {
                last.end = last.end.max(r.end);
            }
            _ => joined.push(r),
        }
    }
    joined
        .into_iter()
        .filter(|r| r.len() >= min)
        .map(|r| Pause {
            len: r.len(),
            cut: Range::new(r.start + PAUSE_KEEP, r.end - PAUSE_KEEP),
        })
        .filter(|p| !p.cut.is_empty())
        .collect()
}

#[cfg(test)]
mod timeline_tests {
    use super::*;
    use vodsmith_core::model::Clip;
    use vodsmith_core::testutil::{GAME, V1, clip, insert, project_with_assets, secs};

    fn r(a: f64, b: f64) -> Range {
        Range::new(Ns::from_secs_f64(a), Ns::from_secs_f64(b))
    }

    /// 5 s of quiet each side of a cut: too short alone, 10 s together.
    fn quiet_both_sides() -> dead_air::DeadAirInputs {
        let quiet = vec![r(15.0, 20.0), r(40.0, 45.0)];
        dead_air::DeadAirInputs {
            duration: secs(60),
            mic_silent: Some(quiet.clone()),
            game_quiet: Some(quiet.clone()),
            visual_low: Some(quiet),
            loading: Some(vec![]),
            events: Some(vec![]),
            speech: Some(vec![]),
        }
    }

    /// Source 0-20 then 40-60 (20-40 was cut).
    fn cut_project() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(11, V1, secs(0), secs(20)),
                Clip {
                    source_in: secs(40),
                    ..clip(12, V1, secs(20), secs(20))
                },
            ],
        );
        p
    }

    #[test]
    fn quiet_that_a_cut_brought_together_is_found_across_it() {
        let params = DeadAirParams::default();
        // Each recording on its own: neither 5 s stretch is long enough.
        assert!(dead_air::score_candidates(&quiet_both_sides(), &params).is_empty());
        let p = cut_project();
        let per_asset = HashMap::from([(GAME, (quiet_both_sides(), vec![]))]);
        let cuts = timeline_cuts(&p, &per_asset, &params, None);
        assert_eq!(cuts.len(), 2, "{cuts:?}");
        assert!(cuts.iter().all(|c| c.source.asset == GAME));
        assert!(cuts.iter().all(|c| c.reason.ends_with("(across a cut)")));
        // One piece ends at the cut, the other starts at it.
        assert_eq!(cuts[0].source.range.end, secs(20));
        assert_eq!(cuts[1].source.range.start, secs(40));
        assert!(cuts[0].source.range.start >= secs(15));
        assert!(cuts[1].source.range.end <= secs(45));
    }

    #[test]
    fn sped_up_clips_and_unanalysed_ones_are_left_alone() {
        let params = DeadAirParams::default();
        let mut p = cut_project();
        for c in &mut p.clips {
            if c.id == ClipId(12) {
                c.speed = vodsmith_core::time::Speed::new(4, 1).unwrap();
                c.duration = secs(5);
            }
        }
        let per_asset = HashMap::from([(GAME, (quiet_both_sides(), vec![]))]);
        assert!(timeline_cuts(&p, &per_asset, &params, None).is_empty());
        let p = cut_project();
        assert!(timeline_cuts(&p, &HashMap::new(), &params, Some(secs(1))).is_empty());
    }

    #[test]
    fn pauses_are_tightened_to_a_breath_each_side() {
        let params = DeadAirParams::default();
        let mut talk = quiet_both_sides();
        // Talking over a busy game: only the mic is quiet, 2.5 s and 1 s.
        talk.mic_silent = Some(vec![r(5.0, 7.5), r(10.0, 11.0)]);
        talk.game_quiet = Some(vec![]);
        talk.visual_low = Some(vec![]);
        let p = cut_project();
        let per_asset = HashMap::from([(GAME, (talk.clone(), vec![]))]);
        assert!(timeline_cuts(&p, &per_asset, &params, None).is_empty());
        let cuts = timeline_cuts(&p, &per_asset, &params, Some(Ns::from_secs_f64(2.0)));
        assert_eq!(cuts.len(), 1, "{cuts:?}");
        assert_eq!(cuts[0].source.range, r(5.3, 7.2));
        assert_eq!(cuts[0].reason, "pause 2.5 s");
        // A pause the cut made: 1.5 s before it and 1.5 s after.
        talk.mic_silent = Some(vec![r(18.5, 20.0), r(40.0, 41.5)]);
        let per_asset = HashMap::from([(GAME, (talk, vec![]))]);
        let cuts = timeline_cuts(&p, &per_asset, &params, Some(Ns::from_secs_f64(2.0)));
        assert_eq!(cuts.len(), 2, "{cuts:?}");
        assert_eq!(cuts[0].source.range, r(18.8, 20.0));
        assert_eq!(cuts[1].source.range, r(40.0, 41.2));
        assert!(
            cuts[0].reason.starts_with("pause 3.0 s"),
            "{}",
            cuts[0].reason
        );
    }
}

#[cfg(test)]
mod voice_over_tests {
    use super::*;
    use vodsmith_core::ducking::{BoostParams, DuckUnder};
    use vodsmith_core::edit::Executor;
    use vodsmith_core::model::{Author, EffectOwner, EffectParams};
    use vodsmith_core::testutil::{A1, A2, GAME, clip, insert, project_with_assets, secs};
    use vodsmith_media::transcript::Transcript;
    use vodsmith_media::voiceover::{AssetVoiceOver, TimelineVoiceOver};

    fn found(spans: Vec<Range>, full: Vec<Range>) -> TimelineVoiceOver {
        TimelineVoiceOver {
            assets: vec![AssetVoiceOver {
                asset: GAME,
                stream: 1,
                spans,
                full,
                transcript: Transcript {
                    model: "test".into(),
                    language: "en".into(),
                    segments: Vec::new(),
                },
            }],
            ..Default::default()
        }
    }

    /// A1 the Mic track, A2 the Game track, each with GAME's matching stream.
    fn project() -> Project {
        let mut p = project_with_assets();
        for (t, role) in [(A1, AudioRole::Mic), (A2, AudioRole::Game)] {
            p.tracks.iter_mut().find(|x| x.id == t).unwrap().role = Some(role);
        }
        let mut mic = clip(10, A1, secs(0), secs(30));
        mic.stream_index = Some(0);
        let mut game = clip(11, A2, secs(0), secs(30));
        game.stream_index = Some(1);
        insert(&mut p, vec![mic, game]);
        p
    }

    #[test]
    fn voice_over_first_boosts_over_the_mic_and_ducks_it_once() {
        let mut p = project();
        let r = |a, b| Range::new(secs(a), secs(b));
        let f = found(vec![r(10, 12)], vec![r(10, 14)]);
        let cmds = voice_over_first(&p, &f);
        assert_eq!(cmds.len(), 3, "{cmds:?}");
        let batch = and_then(None, cmds).unwrap();
        Executor::execute(&mut p, batch, Author::User).unwrap();
        assert_eq!(p.voice_over[0].full, vec![r(10, 14)]);
        let boost = p.effects_of(EffectOwner::Track(A2))[0].clone();
        assert!(matches!(boost.params, EffectParams::Boost(b) if b.over_mic));
        let duck = p.effects_of(EffectOwner::Track(A1))[0].clone();
        assert!(matches!(duck.params, EffectParams::Duck(d) if d.under == DuckUnder::VoiceOver));
        assert!(
            duck.keys_of(vodsmith_core::effect::EffectParam::Duck)
                .is_some_and(|k| !k.is_empty())
        );
        // Run again: nothing more to do.
        assert!(voice_over_first(&p, &f).is_empty());
        // Nothing found: nothing added.
        assert!(voice_over_first(&project(), &found(vec![], vec![])).is_empty());
    }

    #[test]
    fn a_cut_kept_as_voice_over_is_boosted_not_cut_and_not_proposed_again() {
        use vodsmith_core::effect::EffectParam;
        use vodsmith_core::model::{CutStatus, NewSuggestedCut, SourceRange};
        use vodsmith_core::roughcut::plan_rough_cut;
        let mut p = project();
        let r = |a, b| Range::new(secs(a), secs(b));
        let new = |a, b| NewSuggestedCut {
            source: SourceRange {
                asset: GAME,
                range: r(a, b),
            },
            reason: "mic silent".into(),
            confidence: 0.9,
        };
        Executor::execute(
            &mut p,
            EditCommand::ProposeCuts {
                cuts: vec![new(5, 9)],
            },
            Author::User,
        )
        .unwrap();
        let id = p.suggested_cuts[0].id;
        let length = p.timeline_duration();
        // No voice-over was transcribed: keeping it adds the boost and the
        // duck, and both follow the kept range.
        let keep = keep_as_voice_over(&p, vec![id]);
        Executor::execute(&mut p, keep, Author::User).unwrap();
        assert_eq!(p.suggested_cuts[0].status, CutStatus::VoiceOver);
        assert_eq!(p.timeline_duration(), length, "nothing is cut");
        let boost = p.effects_of(EffectOwner::Track(A2))[0].clone();
        let keys = boost.keys_of(EffectParam::Boost).expect("boost keys");
        assert!(
            keys.iter()
                .any(|k| k.at >= secs(5) && k.at <= secs(9) && k.value > 1.9),
            "{keys:?}"
        );
        let duck = p.effects_of(EffectOwner::Track(A1))[0].clone();
        assert!(
            duck.keys_of(EffectParam::Duck)
                .is_some_and(|k| !k.is_empty())
        );
        // Kept twice: the effects are there, so only the keep is sent.
        assert!(matches!(
            keep_as_voice_over(&p, vec![id]),
            EditCommand::KeepAsVoiceOver { .. }
        ));
        // A rough cut that would cut into it again skips it.
        let plan = plan_rough_cut(&p, vec![new(7, 12), new(20, 25)], Author::User);
        assert_eq!(plan.proposed.len(), 1);
        assert_eq!(plan.skipped_rejected, 1);
        // Rejecting it instead clears the boost.
        Executor::execute(
            &mut p,
            EditCommand::RejectCuts { ids: vec![id] },
            Author::User,
        )
        .unwrap();
        assert_eq!(p.suggested_cuts[0].status, CutStatus::Rejected);
        let boost = p.effects_of(EffectOwner::Track(A2))[0].clone();
        assert!(
            boost
                .keys_of(EffectParam::Boost)
                .is_none_or(<[_]>::is_empty),
            "{boost:?}"
        );
    }

    #[test]
    fn an_existing_boost_is_turned_to_go_over_the_mic() {
        let mut p = project();
        let r = |a, b| Range::new(secs(a), secs(b));
        Executor::execute(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Track(A2),
                params: EffectParams::Boost(BoostParams {
                    amount_db: 9.0,
                    ..BoostParams::DEFAULT
                }),
                index: None,
            },
            Author::User,
        )
        .unwrap();
        let cmds = voice_over_first(&p, &found(vec![r(1, 2)], vec![r(1, 2)]));
        assert!(
            cmds.iter().any(|c| matches!(
                c,
                EditCommand::EditEffect {
                    params: Some(EffectParams::Boost(BoostParams {
                        amount_db: 9.0,
                        over_mic: true,
                        ..
                    })),
                    ..
                }
            )),
            "{cmds:?}"
        );
        // Wrapped with a rough cut command it is one batch.
        let rough = EditCommand::ClearPendingCuts {
            author: Some(Author::User),
        };
        assert!(matches!(
            and_then(Some(rough.clone()), Vec::new()),
            Some(EditCommand::ClearPendingCuts { .. })
        ));
        assert!(matches!(
            and_then(Some(rough), cmds),
            Some(EditCommand::Batch { commands }) if matches!(commands[0], EditCommand::ClearPendingCuts { .. })
        ));
    }
}
