//! Read endpoints: compact, paginated views of the
//! project snapshot and the analysis cache. Everything here is read-only and
//! works on an `Arc<Project>` snapshot, so it never holds the session lock.
//!
//! Transcript and event times are anchored in source time (decision Q10) and
//! mapped onto the timeline through the clips that show them; anything that
//! is not on the timeline (cut text) is left out.

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::model::{
    AssetId, ClipContent, CutStatus, Project, SourceRange, TitlePreset, TrackId, TrackKind,
    TransitionKind,
};
use vodsmith_core::time::{Ns, Range, parse_time};
use vodsmith_media::cache::{ArtifactKind, ArtifactStatus, CacheDb};
use vodsmith_media::logevents::{anchor_for_asset, events_params_hash, load_events};
use vodsmith_media::transcript::Transcript;

use crate::dto::*;
use crate::server::{ApiError, AppState, OpResult, Reply, respond_op};

const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 1000;
/// A page stops once its items serialize to about this many bytes.
const PAGE_BYTES: usize = 8_000;

// ---------------------------------------------------------------- plumbing

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(e.to_string())
}

/// Runs a read on the snapshot off the async workers, stamped with the
/// snapshot's own revision.
async fn read_op<T, F>(st: &AppState, f: F) -> OpResult<T>
where
    T: Send + 'static,
    F: FnOnce(&Project, Option<&CacheDb>) -> Result<T, ApiError> + Send + 'static,
{
    let snap = st.shared.snapshot();
    let revision = snap.revision;
    let cache = st.cache.clone();
    match tokio::task::spawn_blocking(move || f(&snap, cache.as_ref())).await {
        Ok(data) => data.map(|data| Reply { revision, data }),
        Err(e) => Err(internal(format!("read task failed: {e}"))),
    }
}

fn params<P>(q: Result<Query<P>, QueryRejection>) -> Result<P, ApiError> {
    q.map(|Query(p)| p)
        .map_err(|e| ApiError::BadRequest(e.body_text()))
}

fn need_cache(cache: Option<&CacheDb>) -> Result<&CacheDb, ApiError> {
    cache.ok_or_else(|| internal("the analysis cache is unavailable"))
}

/// Integer nanoseconds, or anything `parse_time` takes (`1:02:03.5`, `90s`).
fn parse_t(p: &Project, name: &str, v: &Option<String>) -> Result<Option<Ns>, ApiError> {
    v.as_deref().map(|v| parse_ns(p, name, v)).transpose()
}

/// One time argument (see [`parse_t`]); `name` is the field for the error.
pub(crate) fn parse_ns(p: &Project, name: &str, v: &str) -> Result<Ns, ApiError> {
    let v = v.trim();
    if let Ok(n) = v.parse::<i64>() {
        return Ok(Ns(n));
    }
    parse_time(v, p.settings.fps).map_err(|e| ApiError::BadRequest(format!("`{name}`: {e}")))
}

fn window(
    p: &Project,
    start: &Option<String>,
    end: &Option<String>,
) -> Result<Option<Range>, ApiError> {
    let s = parse_t(p, "start", start)?;
    let e = parse_t(p, "end", end)?;
    if let Some(s) = s
        && s < Ns::ZERO
    {
        return Err(ApiError::BadRequest(
            "`start` must not be negative".to_string(),
        ));
    }
    if let Some(e) = e
        && e <= s.unwrap_or(Ns::ZERO)
    {
        return Err(ApiError::BadRequest(if s.is_some() {
            "`end` must be after `start`".to_string()
        } else {
            "`end` must be after the start of the timeline (0:00)".to_string()
        }));
    }
    Ok(match (s, e) {
        (None, None) => None,
        (s, e) => Some(Range::new(s.unwrap_or(Ns::ZERO), e.unwrap_or(Ns(i64::MAX)))),
    })
}

/// `cursor` and `limit` (repeated in each query struct: serde's `flatten`
/// turns numbers into strings for URL queries).
#[derive(Default)]
struct PageQuery {
    cursor: Option<String>,
    limit: Option<usize>,
}

/// Takes the page starting at the cursor: at most `limit` items and, past the
/// first, at most [`PAGE_BYTES`] of JSON.
fn paginate<T: Serialize>(all: Vec<T>, q: &PageQuery) -> Result<Page<T>, ApiError> {
    let start = match &q.cursor {
        None => 0,
        Some(c) => c
            .parse::<usize>()
            .map_err(|_| ApiError::BadRequest(format!("bad cursor {c:?}")))?,
    };
    if q.limit == Some(0) {
        return Err(ApiError::BadRequest(
            "`limit` must be at least 1".to_string(),
        ));
    }
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let total = all.len();
    let mut items = Vec::new();
    let mut bytes = 0;
    for item in all.into_iter().skip(start).take(limit) {
        bytes += serde_json::to_vec(&item).map_or(0, |b| b.len() + 1);
        if !items.is_empty() && bytes > PAGE_BYTES {
            break;
        }
        items.push(item);
    }
    let next = start + items.len();
    Ok(Page {
        items,
        total,
        next_cursor: (next < total).then(|| next.to_string()),
        warnings: Vec::new(),
    })
}

fn time_range(r: Range) -> TimeRange {
    TimeRange {
        t: clock(r.start),
        t_ns: r.start.0,
        end: clock(r.end),
        end_ns: r.end.0,
    }
}

fn asset_name(p: &Project, id: AssetId) -> String {
    p.asset(id)
        .and_then(|a| a.path.file_name())
        .map_or_else(|| id.to_string(), |n| n.to_string_lossy().into_owned())
}

// ------------------------------------------------------------------ status

fn artifact_state(db: Option<&CacheDb>, key: &str, kind: ArtifactKind) -> ArtifactState {
    match db.and_then(|db| db.latest_status(key, kind).ok().flatten()) {
        Some(ArtifactStatus::Ready) => ArtifactState::Ready,
        Some(ArtifactStatus::Failed) => ArtifactState::Failed,
        None => ArtifactState::Missing,
    }
}

fn track_summaries(p: &Project) -> Vec<TrackSummary> {
    p.tracks
        .iter()
        .map(|t| TrackSummary {
            id: t.id.to_string(),
            name: t.name.clone(),
            kind: match t.kind {
                TrackKind::Video => "video",
                TrackKind::Audio => "audio",
                TrackKind::Overlay => "overlay",
            }
            .into(),
            muted: t.muted,
            solo: t.solo,
            gain: t.gain,
            clips: p.clips_on_track(t.id).len(),
        })
        .collect()
}

fn build_status(p: &Project, db: Option<&CacheDb>, undo_depth: usize, redo_depth: usize) -> Status {
    let duration = p.timeline_duration();
    Status {
        duration: clock(duration),
        duration_ns: duration.0,
        fps: format!("{}/{}", p.settings.fps.num, p.settings.fps.den),
        width: p.settings.width,
        height: p.settings.height,
        tracks: track_summaries(p),
        clip_count: p.clips.len(),
        asset_count: p.assets.len(),
        marker_count: p.markers.len(),
        transition_count: p.transitions.len(),
        pending_cuts: p
            .suggested_cuts
            .iter()
            .filter(|c| c.status == CutStatus::Pending)
            .count(),
        undo_depth,
        redo_depth,
        // What the cache holds; jobs still running are listed by
        // `/v1/jobs` (the `jobs` tool).
        analysis: p
            .assets
            .iter()
            .map(|a| AssetAnalysis {
                asset: a.id.to_string(),
                name: asset_name(p, a.id),
                transcript: artifact_state(db, &a.cache_key, ArtifactKind::Transcript),
                silence: artifact_state(db, &a.cache_key, ArtifactKind::Silence),
                activity: artifact_state(db, &a.cache_key, ArtifactKind::Activity),
                events: artifact_state(db, &a.cache_key, ArtifactKind::Events),
            })
            .collect(),
    }
}

pub(crate) async fn status_op(st: AppState) -> OpResult<Status> {
    let (undo, redo) = st
        .shared
        .read(|s| (s.stack().undo_steps(), s.stack().redo_steps()));
    read_op(&st, move |p, db| Ok(build_status(p, db, undo, redo))).await
}

pub(crate) async fn status(State(st): State<AppState>) -> Response {
    respond_op(&st, status_op(st.clone()).await)
}

// ---------------------------------------------------------------- timeline

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub(crate) struct TimelineQuery {
    /// Only clips on this track id (`t3`).
    track: Option<String>,
    /// Start of the window: `1:02:03.5`, `90s`, `5400f` (frames) or integer nanoseconds.
    start: Option<String>,
    /// End of the window, same formats as `start`.
    end: Option<String>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
    /// Page size (default 100, max 1000; a page also stops at about 8 KB).
    limit: Option<usize>,
}

fn transition_summaries(p: &Project) -> Vec<TransitionSummary> {
    p.transitions
        .iter()
        .map(|t| {
            let at = p.clip(t.right).map_or(Ns::ZERO, |r| r.timeline_start);
            let (left_handle, right_handle) = p.transition_handles(t).unwrap_or_default();
            TransitionSummary {
                id: t.id.to_string(),
                track: t.track.to_string(),
                left: t.left.to_string(),
                right: t.right.to_string(),
                kind: match t.kind {
                    TransitionKind::Dissolve => "dissolve",
                    TransitionKind::DipToBlack => "dip_to_black",
                }
                .to_string(),
                at: clock(at),
                at_ns: at.0,
                duration: clock(t.duration),
                duration_ns: t.duration.0,
                left_handle_ns: left_handle.0,
                right_handle_ns: right_handle.0,
            }
        })
        .collect()
}

fn build_timeline(p: &Project, q: &TimelineQuery) -> Result<Timeline, ApiError> {
    let track: Option<TrackId> = q
        .track
        .as_deref()
        .map(|t| {
            t.parse()
                .map_err(|e| ApiError::BadRequest(format!("`track`: {e}")))
        })
        .transpose()?;
    if let Some(t) = track
        && p.track(t).is_none()
    {
        return Err(ApiError::NotFound(format!("unknown track {t}")));
    }
    let win = window(p, &q.start, &q.end)?;
    let clips: Vec<ClipSummary> = p
        .clips
        .iter()
        .filter(|c| track.is_none_or(|t| c.track == t))
        .filter(|c| win.is_none_or(|w| c.timeline_range_on(p.settings.fps).overlaps(w)))
        .map(|c| {
            let title = match &c.content {
                ClipContent::Title { text, style } => Some((text, style)),
                ClipContent::Media | ClipContent::Image { .. } => None,
            };
            ClipSummary {
                id: c.id.to_string(),
                track: c.track.to_string(),
                asset: c.asset.to_string(),
                t: clock(c.timeline_start),
                t_ns: c.timeline_start.0,
                end: clock(c.timeline_end_on(p.settings.fps)),
                end_ns: c.timeline_end_on(p.settings.fps).0,
                label: c.label.clone().unwrap_or_else(|| match title {
                    Some((text, _)) => text.clone(),
                    None => match &c.content {
                        ClipContent::Image { image, .. } => format!(
                            "image: {}",
                            std::path::Path::new(image).file_name().map_or_else(
                                || image.clone(),
                                |n| n.to_string_lossy().into_owned()
                            )
                        ),
                        _ => asset_name(p, c.asset),
                    },
                }),
                link: c.link_group.map(|l| l.to_string()),
                fade_in_ns: c.fade_in.0,
                fade_out_ns: c.fade_out.0,
                text: title.map(|(t, _)| t.clone()),
                style: title.map(|(_, s)| {
                    match s.preset {
                        TitlePreset::LowerThird => "lower_third",
                        TitlePreset::Center => "center",
                        TitlePreset::Top => "top",
                        TitlePreset::Caption => "caption",
                    }
                    .to_string()
                }),
                size: title.map(|(_, s)| s.size),
                overlay: crate::dto::OverlaySummary::of(&c.content),
            }
        })
        .collect();
    let duration = p.timeline_duration();
    Ok(Timeline {
        transitions: transition_summaries(p),
        duration: clock(duration),
        duration_ns: duration.0,
        tracks: track_summaries(p),
        clips: paginate(
            clips,
            &PageQuery {
                cursor: q.cursor.clone(),
                limit: q.limit,
            },
        )?,
    })
}

pub(crate) async fn timeline_op(st: AppState, q: TimelineQuery) -> OpResult<Timeline> {
    read_op(&st, move |p, _| build_timeline(p, &q)).await
}

pub(crate) async fn timeline(
    State(st): State<AppState>,
    q: Result<Query<TimelineQuery>, QueryRejection>,
) -> Response {
    let r = match params(q) {
        Ok(q) => timeline_op(st.clone(), q).await,
        Err(e) => Err(e),
    };
    respond_op(&st, r)
}

// -------------------------------------------------------------- transcript

/// A transcript line placed on the timeline, with its source for `find`.
pub(crate) struct Placed {
    pub(crate) range: Range,
    pub(crate) text: String,
    pub(crate) partial: bool,
}

/// Where `[start, end)` of `asset`'s source shows on the timeline: one piece
/// per contiguous run, and whether the piece is shorter than the source span.
fn place(p: &Project, asset: AssetId, start: i64, end: i64) -> Vec<(Range, bool)> {
    if end <= start {
        return p
            .source_to_timeline(asset, Ns(start))
            .into_iter()
            .map(|t| (Range::new(t, t), false))
            .collect();
    }
    let src = SourceRange {
        asset,
        range: Range::new(Ns(start), Ns(end)),
    };
    p.map_source_range_covered(src)
        .into_iter()
        .map(|(r, covered)| (r, covered.0 < end - start))
        .collect()
}

/// Every transcript line that is on the timeline, in timeline order.
/// Assets without a cached transcript contribute nothing.
pub(crate) fn placed_transcript(
    p: &Project,
    db: &CacheDb,
    warnings: &mut Vec<String>,
) -> Result<Vec<Placed>, ApiError> {
    let mut out = Vec::new();
    for a in &p.assets {
        let Some(art) = db
            .latest_artifact(&a.cache_key, ArtifactKind::Transcript)
            .map_err(internal)?
        else {
            warnings.push(format!(
                "no transcript for {}: transcription not run",
                asset_name(p, a.id)
            ));
            continue;
        };
        let Some(data) = art.data else {
            warnings.push(format!(
                "no transcript for {}: transcription failed",
                asset_name(p, a.id)
            ));
            continue;
        };
        let tr = Transcript::from_json(&data).map_err(internal)?;
        for seg in &tr.segments {
            let text = seg.text.trim();
            if text.is_empty() {
                continue;
            }
            for (range, partial) in place(p, a.id, seg.start, seg.end) {
                out.push(Placed {
                    range,
                    text: text.to_string(),
                    partial,
                });
            }
        }
    }
    out.sort_by_key(|l| l.range.start);
    Ok(out)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub(crate) struct RangeQuery {
    /// Start of the window: `1:02:03.5`, `90s`, `5400f` (frames) or integer nanoseconds.
    start: Option<String>,
    /// End of the window, same formats as `start`.
    end: Option<String>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
    /// Page size (default 100, max 1000; a page also stops at about 8 KB).
    limit: Option<usize>,
}

fn build_transcript(
    p: &Project,
    db: &CacheDb,
    q: &RangeQuery,
) -> Result<Page<TranscriptLine>, ApiError> {
    let win = window(p, &q.start, &q.end)?;
    let mut warnings = Vec::new();
    let lines: Vec<TranscriptLine> = placed_transcript(p, db, &mut warnings)?
        .into_iter()
        .filter(|l| win.is_none_or(|w| in_window(l.range, w)))
        .map(|l| TranscriptLine {
            t: clock(l.range.start),
            t_ns: l.range.start.0,
            end_ns: l.range.end.0,
            text: l.text,
            partial: l.partial,
        })
        .collect();
    with_warnings(
        paginate(
            lines,
            &PageQuery {
                cursor: q.cursor.clone(),
                limit: q.limit,
            },
        ),
        warnings,
    )
}

fn with_warnings<T>(
    page: Result<Page<T>, ApiError>,
    warnings: Vec<String>,
) -> Result<Page<T>, ApiError> {
    page.map(|mut pg| {
        pg.warnings = warnings;
        pg
    })
}

/// Overlap that also admits zero-length items inside the window.
fn in_window(r: Range, w: Range) -> bool {
    if r.is_empty() {
        w.start <= r.start && r.start < w.end
    } else {
        r.overlaps(w)
    }
}

pub(crate) async fn transcript_op(st: AppState, q: RangeQuery) -> OpResult<Page<TranscriptLine>> {
    read_op(&st, move |p, db| build_transcript(p, need_cache(db)?, &q)).await
}

pub(crate) async fn transcript(
    State(st): State<AppState>,
    q: Result<Query<RangeQuery>, QueryRejection>,
) -> Response {
    let r = match params(q) {
        Ok(q) => transcript_op(st.clone(), q).await,
        Err(e) => Err(e),
    };
    respond_op(&st, r)
}

// ------------------------------------------------------------------ events

pub(crate) struct PlacedEvent {
    pub(crate) kind: String,
    pub(crate) range: Range,
    pub(crate) label: String,
}

fn kind_name(k: &vodsmith_media::gamelog::GameEventKind) -> String {
    use vodsmith_media::gamelog::GameEventKind as K;
    match k {
        K::Fight => "fight".into(),
        K::Death => "death".into(),
        K::LevelUp => "level_up".into(),
        K::Loot => "loot".into(),
        K::Zone => "zone".into(),
        K::Custom(s) => s.to_lowercase(),
    }
}

/// Every cached game-log event that is on the timeline, in timeline order.
pub(crate) fn placed_events(
    p: &Project,
    db: &CacheDb,
    warnings: &mut Vec<String>,
) -> Result<Vec<PlacedEvent>, ApiError> {
    let mut out = Vec::new();
    if p.logs.is_empty() {
        warnings.push("no game log attached".to_string());
    }
    for log in &p.logs {
        for asset_id in &log.applies_to {
            let Some(asset) = p.asset(*asset_id) else {
                continue;
            };
            let Some(anchor) = anchor_for_asset(asset) else {
                continue;
            };
            // A missing or changed log file means nothing valid is cached.
            let Ok(hash) = events_params_hash(&log.parser_id, &log.path, anchor) else {
                continue;
            };
            let Some(events) =
                load_events(db, &asset.cache_key, &hash, log.offset_ns, asset.duration)
                    .map_err(internal)?
            else {
                warnings.push(format!(
                    "no events cached for {}: the game log has not been analyzed",
                    asset_name(p, asset.id)
                ));
                continue;
            };
            for e in events {
                let span = e.end.map(|end| end - e.start);
                for (t, speed) in p.source_to_timeline_with_speed(asset.id, e.start) {
                    out.push(PlacedEvent {
                        kind: kind_name(&e.kind),
                        range: Range::new(t, t + speed.to_timeline(span.unwrap_or(Ns::ZERO))),
                        label: e.label.clone(),
                    });
                }
            }
        }
    }
    out.sort_by_key(|e| e.range.start);
    Ok(out)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub(crate) struct EventsQuery {
    /// Event kind: fight, death, level_up, loot, zone or a custom kind.
    kind: Option<String>,
    /// Start of the window: `1:02:03.5`, `90s`, `5400f` (frames) or integer nanoseconds.
    start: Option<String>,
    /// End of the window, same formats as `start`.
    end: Option<String>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
    /// Page size (default 100, max 1000; a page also stops at about 8 KB).
    limit: Option<usize>,
}

fn build_events(
    p: &Project,
    db: &CacheDb,
    q: &EventsQuery,
) -> Result<Page<EventSummary>, ApiError> {
    let win = window(p, &q.start, &q.end)?;
    let kind = q
        .kind
        .as_ref()
        .map(|k| k.to_lowercase().replace(['-', ' '], "_"));
    let mut warnings = Vec::new();
    let events: Vec<EventSummary> = placed_events(p, db, &mut warnings)?
        .into_iter()
        .filter(|e| kind.as_ref().is_none_or(|k| &e.kind == k))
        .filter(|e| win.is_none_or(|w| in_window(e.range, w)))
        .map(|e| EventSummary {
            kind: e.kind,
            t: clock(e.range.start),
            t_ns: e.range.start.0,
            end_ns: (!e.range.is_empty()).then_some(e.range.end.0),
            label: e.label,
        })
        .collect();
    with_warnings(
        paginate(
            events,
            &PageQuery {
                cursor: q.cursor.clone(),
                limit: q.limit,
            },
        ),
        warnings,
    )
}

pub(crate) async fn events_op(st: AppState, q: EventsQuery) -> OpResult<Page<EventSummary>> {
    read_op(&st, move |p, db| build_events(p, need_cache(db)?, &q)).await
}

pub(crate) async fn events(
    State(st): State<AppState>,
    q: Result<Query<EventsQuery>, QueryRejection>,
) -> Response {
    let r = match params(q) {
        Ok(q) => events_op(st.clone(), q).await,
        Err(e) => Err(e),
    };
    respond_op(&st, r)
}

// ----------------------------------------------------------- suggested cuts

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub(crate) struct CutsQuery {
    /// Only cuts with at least this confidence (0.0 to 1.0).
    min_confidence: Option<f32>,
    /// `pending` | `accepted` | `rejected`; default: all.
    status: Option<String>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
    /// Page size (default 100, max 1000; a page also stops at about 8 KB).
    limit: Option<usize>,
}

fn build_cuts(p: &Project, q: &CutsQuery) -> Result<Page<SuggestedCutSummary>, ApiError> {
    let status = match q.status.as_deref().map(str::to_lowercase).as_deref() {
        None | Some("") | Some("all") => None,
        Some("pending") => Some(CutStatus::Pending),
        Some("accepted") => Some(CutStatus::Accepted),
        Some("rejected") => Some(CutStatus::Rejected),
        Some("voice_over" | "voiceover" | "voice-over") => Some(CutStatus::VoiceOver),
        Some(other) => {
            return Err(ApiError::BadRequest(format!(
                "`status`: expected pending, accepted, rejected or voice_over, got {other:?}"
            )));
        }
    };
    let min = q.min_confidence.unwrap_or(0.0);
    if !min.is_finite() || !(0.0..=1.0).contains(&min) {
        return Err(ApiError::BadRequest(
            "`min_confidence` must be a number between 0 and 1".to_string(),
        ));
    }
    let mut cuts: Vec<SuggestedCutSummary> = p
        .suggested_cuts
        .iter()
        .filter(|c| c.confidence >= min && status.is_none_or(|s| c.status == s))
        .map(|c| SuggestedCutSummary {
            id: c.id.to_string(),
            status: c.status,
            confidence: c.confidence,
            reason: c.reason.clone(),
            author: c.author,
            asset: c.source.asset.to_string(),
            source_in_ns: c.source.range.start.0,
            source_out_ns: c.source.range.end.0,
            stale: p.is_stale(c),
            ranges: p
                .cut_timeline_ranges(c)
                .into_iter()
                .map(time_range)
                .collect(),
        })
        .collect();
    // Timeline order; stale cuts (no position) last.
    cuts.sort_by_key(|c| (c.stale, c.ranges.first().map_or(i64::MAX, |r| r.t_ns)));
    paginate(
        cuts,
        &PageQuery {
            cursor: q.cursor.clone(),
            limit: q.limit,
        },
    )
}

pub(crate) async fn suggested_cuts_op(
    st: AppState,
    q: CutsQuery,
) -> OpResult<Page<SuggestedCutSummary>> {
    read_op(&st, move |p, _| build_cuts(p, &q)).await
}

pub(crate) async fn suggested_cuts(
    State(st): State<AppState>,
    q: Result<Query<CutsQuery>, QueryRejection>,
) -> Response {
    let r = match params(q) {
        Ok(q) => suggested_cuts_op(st.clone(), q).await,
        Err(e) => Err(e),
    };
    respond_op(&st, r)
}

// -------------------------------------------------------------------- find

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub(crate) struct FindQuery {
    /// Text to look for (case-insensitive) in transcript lines and event labels.
    #[serde(alias = "q")]
    query: Option<String>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
    /// Page size (default 100, max 1000; a page also stops at about 8 KB).
    limit: Option<usize>,
}

fn build_find(p: &Project, db: &CacheDb, q: &FindQuery) -> Result<Page<FindHit>, ApiError> {
    let needle = q
        .query
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_lowercase();
    if needle.is_empty() {
        return Err(ApiError::BadRequest("`query` must not be empty".into()));
    }
    let mut warnings = Vec::new();
    let mut hits: Vec<FindHit> = placed_transcript(p, db, &mut warnings)?
        .into_iter()
        .filter(|l| l.text.to_lowercase().contains(&needle))
        .map(|l| FindHit {
            kind: HitKind::Transcript,
            event_kind: None,
            t: clock(l.range.start),
            t_ns: l.range.start.0,
            text: l.text,
        })
        .collect();
    hits.extend(
        placed_events(p, db, &mut warnings)?
            .into_iter()
            .filter(|e| e.label.to_lowercase().contains(&needle))
            .map(|e| FindHit {
                kind: HitKind::Event,
                event_kind: Some(e.kind),
                t: clock(e.range.start),
                t_ns: e.range.start.0,
                text: e.label,
            }),
    );
    hits.sort_by_key(|h| h.t_ns);
    with_warnings(
        paginate(
            hits,
            &PageQuery {
                cursor: q.cursor.clone(),
                limit: q.limit,
            },
        ),
        warnings,
    )
}

pub(crate) async fn find_op(st: AppState, q: FindQuery) -> OpResult<Page<FindHit>> {
    read_op(&st, move |p, db| build_find(p, need_cache(db)?, &q)).await
}

pub(crate) async fn find(
    State(st): State<AppState>,
    q: Result<Query<FindQuery>, QueryRejection>,
) -> Response {
    let r = match params(q) {
        Ok(q) => find_op(st.clone(), q).await,
        Err(e) => Err(e),
    };
    respond_op(&st, r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::router;
    use crate::shared::SharedSession;
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::model::{Author, NewSuggestedCut};
    use vodsmith_core::session::ProjectSession;
    use vodsmith_core::testutil::{GAME, V1, clip, project_with_assets, secs};
    use vodsmith_media::cache::Artifact;
    use vodsmith_media::gamelog::{GameEvent, GameEventKind, LogTime};
    use vodsmith_media::logevents::{CachedEvents, select_for_asset};
    use vodsmith_media::transcript::{Segment, Transcript};

    struct Rig {
        _tmp: tempfile::TempDir,
        shared: SharedSession,
        app: Router,
    }

    fn seg(start: i64, end: i64, text: &str) -> Segment {
        Segment {
            start: secs(start).0,
            end: secs(end).0,
            text: format!(" {text}"),
            words: vec![],
        }
    }

    /// Timeline: source 0..30 at 0, then source 40..50 at 30 (source 30..40
    /// is cut out). A transcript, a log with two events and two cuts.
    fn rig() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut asset = project_with_assets().assets[0].clone();
        assert_eq!(asset.id, GAME);
        asset.path = dir.join("2026-10-22 21-14-03.mkv");
        let log = dir.join("eqlog_Bob_srv.txt");
        std::fs::write(&log, "x").unwrap();

        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(30, 1),
            1920,
            1080,
        );
        let session = ProjectSession::create(dir.join("proj"), settings).unwrap();
        let shared = SharedSession::new(session);
        let run = |cmd| shared.execute(cmd, Author::User, None, None).unwrap();
        run(EditCommand::AddAsset {
            asset: asset.clone(),
        });
        let mut second = clip(11, V1, secs(30), secs(10));
        second.source_in = secs(40);
        run(EditCommand::InsertClips {
            clips: vec![clip(10, V1, secs(0), secs(30)), second],
        });
        run(EditCommand::AttachLog {
            path: log.clone(),
            parser_id: "eq".into(),
            character: None,
            offset: Ns::ZERO,
            applies_to: vec![GAME],
        });
        shared
            .execute(
                EditCommand::ProposeCuts {
                    cuts: vec![
                        NewSuggestedCut {
                            source: SourceRange {
                                asset: GAME,
                                range: Range::new(secs(10), secs(12)),
                            },
                            reason: "dead air".into(),
                            confidence: 0.9,
                        },
                        NewSuggestedCut {
                            source: SourceRange {
                                asset: GAME,
                                range: Range::new(secs(33), secs(36)),
                            },
                            reason: "stale".into(),
                            confidence: 0.3,
                        },
                    ],
                },
                Author::Agent,
                None,
                None,
            )
            .unwrap();

        let db = shared.read(|s| CacheDb::open(s.paths())).unwrap();
        let tr = Transcript {
            model: "tiny".into(),
            language: "en".into(),
            segments: vec![
                seg(1, 3, "hello world"),
                seg(28, 32, "Boss down"),
                seg(32, 35, "this part was cut"),
                seg(45, 46, "the big BOSS again"),
            ],
        };
        db.put_artifact(&Artifact::ready(
            &asset.cache_key,
            ArtifactKind::Transcript,
            "h",
            None,
            Some(tr.to_json().unwrap()),
        ))
        .unwrap();
        let anchor = anchor_for_asset(&asset).unwrap();
        let ev = |at: i64, kind, label: &str| GameEvent {
            kind,
            start: LogTime(anchor.local_secs + at),
            end: None,
            label: label.into(),
            raw: String::new(),
        };
        let cached: CachedEvents = select_for_asset(
            vec![
                ev(5, GameEventKind::Fight, "Fight: a goblin"),
                ev(36, GameEventKind::Death, "cut event"),
                ev(45, GameEventKind::Death, "You died to the Boss"),
            ],
            anchor,
            asset.duration,
        );
        let hash = events_params_hash("eq", &log, anchor).unwrap();
        db.put_artifact(&Artifact::ready(
            &asset.cache_key,
            ArtifactKind::Events,
            &hash,
            None,
            Some(serde_json::to_vec(&cached).unwrap()),
        ))
        .unwrap();

        let app = router(shared.clone(), "t0ken".into());
        Rig {
            _tmp: tmp,
            shared,
            app,
        }
    }

    async fn get(app: &Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .uri(uri)
            .header("host", "127.0.0.1:1")
            .header("authorization", "Bearer t0ken")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn status_summarizes_the_project() {
        let r = rig();
        let (s, v) = get(&r.app, "/v1/status").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["revision"], r.shared.revision());
        let d = &v["data"];
        assert_eq!(d["clip_count"], 2);
        assert_eq!(d["duration_ns"], 40_000_000_000i64);
        assert_eq!(d["duration"], "0:00:40.000");
        assert_eq!(d["pending_cuts"], 2);
        // The seed is four single-entry steps.
        assert_eq!(d["undo_depth"], 4);
        assert_eq!(d["redo_depth"], 0);
        assert_eq!(d["tracks"].as_array().unwrap().len(), 4);
        assert_eq!(d["analysis"][0]["transcript"], "ready");
        assert_eq!(d["analysis"][0]["events"], "ready");
        assert_eq!(d["analysis"][0]["silence"], "missing");
    }

    #[tokio::test]
    async fn timeline_lists_clips_and_paginates() {
        let r = rig();
        let (_, v) = get(&r.app, "/v1/timeline").await;
        let c = &v["data"]["clips"];
        assert_eq!(c["total"], 2);
        assert_eq!(c["items"][1]["t"], "0:00:30.000");
        assert_eq!(c["items"][1]["end_ns"], 40_000_000_000i64);
        assert_eq!(c["items"][0]["label"], "2026-10-22 21-14-03.mkv");
        assert!(c["next_cursor"].is_null());

        let (_, v) = get(&r.app, "/v1/timeline?limit=1").await;
        assert_eq!(v["data"]["clips"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(v["data"]["clips"]["next_cursor"], "1");
        let (_, v) = get(&r.app, "/v1/timeline?limit=1&cursor=1").await;
        assert_eq!(v["data"]["clips"]["items"][0]["id"], "c11");
        assert!(v["data"]["clips"]["next_cursor"].is_null());

        let (_, v) = get(&r.app, "/v1/timeline?start=35s").await;
        assert_eq!(v["data"]["clips"]["total"], 1);
        let (_, v) = get(&r.app, "/v1/timeline?track=t3").await;
        assert_eq!(v["data"]["clips"]["total"], 0);
    }

    #[tokio::test]
    async fn transcript_maps_to_timeline_and_omits_cut_text() {
        let r = rig();
        let (s, v) = get(&r.app, "/v1/transcript").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let items = v["data"]["items"].as_array().unwrap();
        let texts: Vec<_> = items.iter().map(|i| i["text"].as_str().unwrap()).collect();
        assert_eq!(texts, ["hello world", "Boss down", "the big BOSS again"]);
        assert_eq!(items[0]["t"], "0:00:01.000");
        assert_eq!(items[0]["t_ns"], 1_000_000_000i64);
        assert!(items[0].get("partial").is_none());
        // 28..32 is shown for 28..30 only.
        assert_eq!(items[1]["partial"], true);
        assert_eq!(items[1]["end_ns"], 30_000_000_000i64);
        // Source 45 is 5 s into the second clip, which starts at 30.
        assert_eq!(items[2]["t_ns"], 35_000_000_000i64);

        let (_, v) = get(&r.app, "/v1/transcript?start=0:00:20&end=0:00:31").await;
        assert_eq!(v["data"]["total"], 1);
        let (_, v) = get(&r.app, "/v1/transcript?start=34000000000").await;
        assert_eq!(v["data"]["total"], 1);
        let (s, v) = get(&r.app, "/v1/transcript?start=bogus").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"]["code"], "bad_request");
        let (s, _) = get(&r.app, "/v1/transcript?limit=abc").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn events_are_mapped_and_filtered() {
        let r = rig();
        let (s, v) = get(&r.app, "/v1/events").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let items = v["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "the cut event is omitted: {v}");
        assert_eq!(items[0]["kind"], "fight");
        assert_eq!(items[0]["t_ns"], 5_000_000_000i64);
        assert_eq!(items[1]["t_ns"], 35_000_000_000i64);
        let (_, v) = get(&r.app, "/v1/events?kind=death").await;
        assert_eq!(v["data"]["total"], 1);
        let (_, v) = get(&r.app, "/v1/events?end=4s").await;
        assert_eq!(v["data"]["total"], 0);
    }

    #[tokio::test]
    async fn suggested_cuts_are_mapped_and_filtered() {
        let r = rig();
        let (_, v) = get(&r.app, "/v1/suggested_cuts").await;
        let items = v["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["reason"], "dead air");
        assert_eq!(items[0]["stale"], false);
        assert_eq!(items[0]["ranges"][0]["t"], "0:00:10.000");
        assert_eq!(items[0]["author"], "agent");
        assert_eq!(items[0]["status"], "pending");
        assert_eq!(items[1]["stale"], true);
        let (_, v) = get(&r.app, "/v1/suggested_cuts?min_confidence=0.5").await;
        assert_eq!(v["data"]["total"], 1);
        let (_, v) = get(&r.app, "/v1/suggested_cuts?status=accepted").await;
        assert_eq!(v["data"]["total"], 0);
        let (s, _) = get(&r.app, "/v1/suggested_cuts?status=nope").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn find_searches_transcript_and_events_case_insensitively() {
        let r = rig();
        let (_, v) = get(&r.app, "/v1/find?q=boss").await;
        let items = v["data"]["items"].as_array().unwrap();
        let got: Vec<_> = items
            .iter()
            .map(|i| (i["kind"].as_str().unwrap(), i["t_ns"].as_i64().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                ("transcript", 28_000_000_000),
                ("transcript", 35_000_000_000),
                ("event", 35_000_000_000)
            ]
        );
        assert_eq!(items[2]["event_kind"], "death");
        let (_, v) = get(&r.app, "/v1/find?q=zzz").await;
        assert_eq!(v["data"]["total"], 0);
        let (s, _) = get(&r.app, "/v1/find").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    fn bare_rig() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let mut asset = project_with_assets().assets[0].clone();
        asset.path = tmp.path().join("a.mov");
        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(30, 1),
            1920,
            1080,
        );
        let session = ProjectSession::create(tmp.path().join("proj"), settings).unwrap();
        let shared = SharedSession::new(session);
        shared
            .execute(EditCommand::AddAsset { asset }, Author::User, None, None)
            .unwrap();
        let app = router(shared.clone(), "t0ken".into());
        Rig {
            _tmp: tmp,
            shared,
            app,
        }
    }

    #[tokio::test]
    async fn missing_transcript_and_log_are_reported_as_warnings() {
        let r = bare_rig();
        let (s, v) = get(&r.app, "/v1/transcript").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["total"], 0);
        assert_eq!(
            v["data"]["warnings"][0],
            "no transcript for a.mov: transcription not run"
        );
        let (_, v) = get(&r.app, "/v1/events").await;
        assert_eq!(v["data"]["warnings"][0], "no game log attached");
        let (_, v) = get(&r.app, "/v1/find?query=kill").await;
        let w = v["data"]["warnings"].as_array().unwrap();
        assert_eq!(w.len(), 2, "{v}");
        // A project with everything cached has none.
        let full = rig();
        let (_, v) = get(&full.app, "/v1/transcript").await;
        assert!(v["data"].get("warnings").is_none(), "{v}");
    }

    #[tokio::test]
    async fn read_windows_and_limits_are_validated() {
        let r = rig();
        for uri in [
            "/v1/transcript?start=5s&end=2s",
            "/v1/transcript?start=-1s",
            "/v1/transcript?end=0",
            "/v1/events?start=2s&end=1s",
            "/v1/timeline?start=2s&end=2s",
            "/v1/suggested_cuts?min_confidence=1.5",
            "/v1/suggested_cuts?min_confidence=-0.1",
            "/v1/suggested_cuts?min_confidence=NaN",
            "/v1/suggested_cuts?limit=0",
            "/v1/transcript?limit=0",
            "/v1/find?query=boss&limit=0",
            "/v1/find?query=",
            "/v1/find",
        ] {
            let (s, v) = get(&r.app, uri).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{uri}: {v}");
            assert_eq!(v["error"]["code"], "bad_request", "{uri}");
        }
        let (_, v) = get(&r.app, "/v1/find?q=").await;
        let msg = v["error"]["message"].as_str().unwrap();
        assert!(msg.contains("`query`") && !msg.contains("`q`"), "{msg}");
        let (_, v) = get(&r.app, "/v1/suggested_cuts?min_confidence=1.5").await;
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("min_confidence")
        );
        // Valid edges still work, and the old `q` name is accepted.
        let (s, _) = get(&r.app, "/v1/suggested_cuts?min_confidence=1&limit=1").await;
        assert_eq!(s, StatusCode::OK);
        let (s, v) = get(&r.app, "/v1/find?q=boss").await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }

    #[tokio::test]
    async fn unknown_track_is_not_found() {
        let r = rig();
        let (s, v) = get(&r.app, "/v1/timeline?track=t99").await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
        assert_eq!(v["error"]["code"], "not_found");
        assert!(v["error"]["message"].as_str().unwrap().contains("t99"));
        let (s, _) = get(&r.app, "/v1/timeline?track=t1").await;
        assert_eq!(s, StatusCode::OK);
    }

    #[tokio::test]
    async fn read_endpoints_need_the_token() {
        let r = rig();
        let req = Request::builder()
            .uri("/v1/timeline")
            .header("host", "localhost")
            .body(Body::empty())
            .unwrap();
        let resp = r.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn default_pages_of_a_90_minute_project_stay_small() {
        let lines: Vec<TranscriptLine> = (0..2000)
            .map(|i| TranscriptLine {
                t: clock(Ns(i * 2_700_000_000)),
                t_ns: i * 2_700_000_000,
                end_ns: i * 2_700_000_000 + 2_000_000_000,
                text: "and then we pulled the second boss into the corner".into(),
                partial: false,
            })
            .collect();
        let page = paginate(lines, &PageQuery::default()).unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() < 8_500);
        assert!(page.next_cursor.is_some());

        let mut p = project_with_assets();
        let mut clips = Vec::new();
        for i in 0..1000 {
            let mut c = clip(100 + i as u64, V1, secs(i), secs(1));
            c.label = Some(format!("Clip number {i}"));
            clips.push(c);
        }
        p.clips = clips;
        let q = TimelineQuery {
            track: None,
            start: None,
            end: None,
            cursor: None,
            limit: None,
        };
        let tl = build_timeline(&p, &q).unwrap();
        assert!(serde_json::to_vec(&tl.clips).unwrap().len() < 8_500);
        assert_eq!(tl.clips.total, 1000);
    }
}
