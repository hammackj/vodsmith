//! Highlight suggestions for shorts: `suggest_shorts` proposes windows
//! of the timeline, `accept_short_suggestions` turns them into shorts and
//! `reject_short_suggestions` forgets them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, DEFAULT_SHORT_LIMIT, Project, ShortId};
use vodsmith_core::time::Ns;
use vodsmith_media::activity::{ActivityParams, ActivityResult};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::highlights::{
    Highlight, HighlightEvent, HighlightInputs, HighlightKind, HighlightParams, SpeechLine,
    suggest_highlights,
};

use super::{
    DEFAULT_SUGGESTIONS, MAX_SUGGESTIONS, ShortSuggestion, SuggestionView, accept_command, bad,
    opt_ns, suggestion_view,
};
use crate::read;
use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::shared::SharedSession;
use crate::thumbnail::AuthorParam;
use crate::write::{WriteResult, written};

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuggestShortsParams {
    /// The longest a suggestion may be, e.g. `60s` (default 60 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_len: Option<String>,
    /// The length to aim for, e.g. `30s` (default 30 s, at most `max_len`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// How many to propose at most (default 10, at most 40).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// The least heat a window needs, 0.5 to 20 (default 3: one death, a
    /// short fight or a reaction with talk around it). Lower finds more,
    /// weaker candidates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SuggestShortsResult {
    /// Best first. They replace the earlier suggestions.
    pub suggestions: Vec<SuggestionView>,
    /// Which signals were missing, and why there may be none.
    pub warnings: Vec<String>,
}

/// The transcript keywords of the project in `shared` (global and its
/// series').
pub(crate) fn project_keywords(shared: &SharedSession, p: &Project) -> Vec<String> {
    let dir = shared.read(|s| s.paths().root().to_path_buf());
    vodsmith_media::library::keywords_for(&dir, p.metadata.series.as_deref())
}

/// The signals of the whole timeline, mapped to timeline time.
pub(crate) fn gather(
    p: &Project,
    db: &CacheDb,
    keywords: &[String],
    warnings: &mut Vec<String>,
) -> Result<HighlightInputs, ApiError> {
    let events = if p.logs.is_empty() {
        warnings.push("no game log attached: highlights come from the transcript only".into());
        None
    } else {
        Some(
            read::placed_events(p, db, warnings)?
                .into_iter()
                .map(|e| HighlightEvent {
                    kind: HighlightKind::from_name(&e.kind),
                    range: e.range,
                })
                .collect(),
        )
    };
    let mut tw = Vec::new();
    let lines: Vec<SpeechLine> = read::placed_transcript(p, db, &mut tw)?
        .into_iter()
        .map(|l| SpeechLine {
            range: l.range,
            text: l.text,
        })
        .collect();
    let speech = if lines.is_empty() {
        warnings.extend(tw);
        None
    } else {
        Some(lines)
    };
    let mut low = Vec::new();
    let mut any = false;
    for a in p.assets.iter().filter(|a| a.video.is_some()) {
        let Some(r) = ActivityResult::load(db, &a.cache_key, &ActivityParams::default())
            .map_err(|e| ApiError::Internal(e.to_string()))?
        else {
            continue;
        };
        any = true;
        for range in r.low_activity {
            low.extend(
                p.map_source_range(vodsmith_core::model::SourceRange { asset: a.id, range }),
            );
        }
    }
    if !any {
        warnings.push("no video activity analysis cached: the picture is not scored".into());
    }
    // The listed keywords said.
    let keywords = if keywords.is_empty() || speech.is_none() {
        Vec::new()
    } else {
        let captions = vodsmith_media::keywords::timeline_captions(p, db)
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        vodsmith_media::keywords::find_hits(&captions, keywords)
            .into_iter()
            .map(|h| h.range)
            .collect()
    };
    Ok(HighlightInputs {
        duration: p.timeline_duration(),
        events,
        speech,
        low_activity: any.then_some(low),
        keywords,
    })
}

/// Scores `p` from the cached signals; the warnings say what was missing.
pub(super) fn score_highlights(
    p: &Project,
    db: &CacheDb,
    keywords: &[String],
    params: &HighlightParams,
) -> Result<(Vec<Highlight>, Vec<String>), ApiError> {
    let mut warnings = Vec::new();
    let inputs = gather(p, db, keywords, &mut warnings)?;
    if inputs.events.is_none() && inputs.speech.is_none() {
        warnings.push(
            "nothing to score: attach a game log and analyze it, or transcribe the recordings"
                .into(),
        );
    }
    let found = suggest_highlights(&inputs, params);
    if found.is_empty() && (inputs.events.is_some() || inputs.speech.is_some()) {
        warnings.push("no moment scored high enough for a short".into());
    }
    Ok((found, warnings))
}

/// What [`suggest`] stored.
#[derive(Clone, Debug)]
pub struct Suggested {
    pub suggestions: Vec<ShortSuggestion>,
    pub warnings: Vec<String>,
}

/// `suggest_shorts` for the editor: blocking, with the default
/// target and count and `limit` as the longest a suggestion may be. Replaces
/// the open suggestions of `shared`, like the API call does.
pub fn suggest(shared: &SharedSession, db: &CacheDb, limit: Ns) -> Result<Suggested, ApiError> {
    if limit.0 <= 0 {
        return Err(bad("the length limit must be positive"));
    }
    let snap = shared.snapshot();
    let revision = snap.revision;
    let keywords = project_keywords(shared, &snap);
    let (found, warnings) =
        score_highlights(&snap, db, &keywords, &HighlightParams::with_limit(limit))?;
    Ok(Suggested {
        suggestions: shared.replace_short_suggestions(found, revision),
        warnings,
    })
}

pub(crate) async fn suggest_shorts_op(
    st: AppState,
    q: SuggestShortsParams,
) -> OpResult<SuggestShortsResult> {
    let snap = st.shared.snapshot();
    let revision = snap.revision;
    let limit = opt_ns(&snap, "max_len", &q.max_len)?.unwrap_or(DEFAULT_SHORT_LIMIT);
    if limit.0 <= 0 {
        return Err(bad("`max_len` must be positive"));
    }
    let mut params = HighlightParams::with_limit(limit);
    if let Some(t) = opt_ns(&snap, "target", &q.target)? {
        if t.0 <= 0 {
            return Err(bad("`target` must be positive"));
        }
        params.target = t;
    }
    let count = q.count.unwrap_or(DEFAULT_SUGGESTIONS);
    if !(1..=MAX_SUGGESTIONS).contains(&count) {
        return Err(bad(format!("`count` must be 1 to {MAX_SUGGESTIONS}")));
    }
    params.max_count = count;
    if let Some(m) = q.min_score {
        if !(0.5..=20.0).contains(&m) {
            return Err(bad("`min_score` must be 0.5 to 20"));
        }
        params.min_score = m;
    }
    let cache = st.cache.clone();
    let keywords = project_keywords(&st.shared, &snap);
    let found = tokio::task::spawn_blocking(move || {
        let db = cache
            .ok_or_else(|| ApiError::Internal("the analysis cache is unavailable".to_string()))?;
        score_highlights(&snap, &db, &keywords, &params)
    })
    .await
    .unwrap_or_else(|e| Err(ApiError::Internal(format!("suggest task failed: {e}"))))?;
    let (found, warnings) = found;
    let stored = st.shared.replace_short_suggestions(found, revision);
    Ok(Reply {
        revision,
        data: SuggestShortsResult {
            suggestions: stored
                .iter()
                .map(|s| suggestion_view(s, revision))
                .collect(),
            warnings,
        },
    })
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptShortSuggestionsParams {
    /// Suggestion ids (`g1`) from `suggest_shorts` or `list_shorts`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Accept every suggestion.
    #[serde(default)]
    pub all: bool,
    /// The short's name (with one suggestion only). Default `Highlight <start>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Burn captions into the new shorts. Default: no.
    #[serde(default)]
    pub captions: bool,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AcceptShortSuggestionsResult {
    /// The suggestions that became shorts.
    pub accepted: Vec<String>,
    /// The new shorts' ids, in the same order.
    pub shorts: Vec<String>,
    pub edit: WriteResult,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectShortSuggestionsParams {
    /// Suggestion ids (`g1`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Reject every suggestion.
    #[serde(default)]
    pub all: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RejectShortSuggestionsResult {
    pub rejected: Vec<String>,
}

/// The suggestions named by `ids` (or all of them), in the order given.
pub(super) fn pick(
    st: &AppState,
    ids: &[String],
    all: bool,
) -> Result<Vec<ShortSuggestion>, ApiError> {
    let have = st.shared.short_suggestions();
    if all {
        if !ids.is_empty() {
            return Err(bad("give `ids` or `all`, not both"));
        }
        if have.is_empty() {
            return Err(bad("there are no suggestions; call `suggest_shorts` first"));
        }
        return Ok(have);
    }
    if ids.is_empty() {
        return Err(bad("give `ids` (like `g1`) or `all`"));
    }
    ids.iter()
        .map(|id| {
            have.iter()
                .find(|s| s.id.eq_ignore_ascii_case(id.trim()))
                .cloned()
                .ok_or_else(|| {
                    ApiError::NotFound(format!(
                        "no suggestion {id}; the suggestions are {}",
                        if have.is_empty() {
                            "gone (call `suggest_shorts` again)".to_string()
                        } else {
                            have.iter()
                                .map(|s| s.id.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        }
                    ))
                })
        })
        .collect()
}

pub(crate) async fn accept_short_suggestions_op(
    st: AppState,
    q: AcceptShortSuggestionsParams,
) -> OpResult<AcceptShortSuggestionsResult> {
    let picked = pick(&st, &q.ids, q.all)?;
    if q.name.is_some() && picked.len() != 1 {
        return Err(bad("`name` needs exactly one suggestion"));
    }
    let commands: Vec<EditCommand> = picked
        .iter()
        .map(|s| accept_command(s, q.name.clone(), q.captions))
        .collect();
    let cmd = match commands.len() {
        1 => commands.into_iter().next().unwrap_or(EditCommand::Batch {
            commands: Vec::new(),
        }),
        _ => EditCommand::Batch { commands },
    };
    let shared = st.shared.clone();
    let author = q.author.unwrap_or_default();
    let expected = q.expected_revision;
    let before: Vec<ShortId> = shared.snapshot().shorts.iter().map(|s| s.id).collect();
    let out = tokio::task::spawn_blocking(move || match Author::from(author) {
        Author::Agent => shared.execute_as_agent(cmd, expected),
        Author::User => shared.execute(cmd, Author::User, None, expected),
    })
    .await
    .unwrap_or_else(|e| {
        Err(vodsmith_core::session::SessionError::Edit(
            vodsmith_core::edit::EditError::Invalid(format!("edit task failed: {e}")),
        ))
    })
    .map_err(ApiError::Session)?;
    let after = st.shared.snapshot();
    let shorts = after
        .shorts
        .iter()
        .filter(|s| !before.contains(&s.id))
        .map(|s| s.id.to_string())
        .collect();
    let accepted: Vec<String> = picked.iter().map(|s| s.id.clone()).collect();
    st.shared.discard_short_suggestions(&accepted);
    let reply = written(out);
    Ok(Reply {
        revision: reply.revision,
        data: AcceptShortSuggestionsResult {
            accepted,
            shorts,
            edit: reply.data,
        },
    })
}

pub(crate) async fn reject_short_suggestions_op(
    st: AppState,
    q: RejectShortSuggestionsParams,
) -> OpResult<RejectShortSuggestionsResult> {
    let picked = pick(&st, &q.ids, q.all)?;
    let rejected: Vec<String> = picked.into_iter().map(|s| s.id).collect();
    st.shared.discard_short_suggestions(&rejected);
    Ok(Reply {
        revision: st.shared.revision(),
        data: RejectShortSuggestionsResult { rejected },
    })
}
