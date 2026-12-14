//! Transcript keywords over the API and MCP: the lists
//! (`list_keywords`, `set_keywords`: library tools, no episode needed) and,
//! on the open episode, where they are said (`keyword_hits`), what else is
//! worth listing (`suggest_keywords`) and chapters at them
//! (`keyword_chapters`). See `vodsmith_media::keywords`.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::MarkerKind;
use vodsmith_core::time::Ns;
use vodsmith_media::keywords::{self, KeywordHit};
use vodsmith_media::series::SeriesList;

use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::write::{WriteResult, handle, write_op};

fn media(e: vodsmith_media::MediaError) -> ApiError {
    match e {
        vodsmith_media::MediaError::Invalid(m) => ApiError::BadRequest(m),
        e => ApiError::Internal(e.to_string()),
    }
}

/// `list_keywords`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListKeywordsParams {
    /// Only this series (id); default every series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SeriesKeywords {
    pub series: String,
    pub keywords: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct KeywordLists {
    /// Tagged in every video.
    pub global: Vec<String>,
    /// Each series' own, on top of the global ones.
    pub series: Vec<SeriesKeywords>,
}

pub(crate) fn list_keywords_op(q: ListKeywordsParams) -> Result<KeywordLists, ApiError> {
    let list = SeriesList::load_default().map_err(media)?;
    let series = list
        .series
        .iter()
        .filter(|s| q.series.as_deref().is_none_or(|id| id == s.id))
        .map(|s| SeriesKeywords {
            series: s.id.clone(),
            keywords: s.keywords.clone(),
        })
        .collect();
    Ok(KeywordLists {
        global: vodsmith_media::library::global_keywords(),
        series,
    })
}

/// `set_keywords`: change the global list, or a series' (`series`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetKeywordsParams {
    /// The series whose list to change; default the global list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    /// Words or phrases to add.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<String>,
    /// Words or phrases to remove (any case).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
}

/// The list after `add` and `remove`.
fn changed(list: &[String], add: &[String], remove: &[String]) -> Vec<String> {
    let kept: Vec<String> = list
        .iter()
        .filter(|k| {
            !remove
                .iter()
                .any(|r| r.trim().eq_ignore_ascii_case(k.trim()))
        })
        .cloned()
        .collect();
    keywords::merged([&kept[..], add])
}

pub(crate) fn set_keywords_op(q: SetKeywordsParams) -> Result<KeywordLists, ApiError> {
    if q.add.is_empty() && q.remove.is_empty() {
        return Err(ApiError::BadRequest("give `add` and/or `remove`".into()));
    }
    match &q.series {
        None => {
            let now = changed(
                &vodsmith_media::library::global_keywords(),
                &q.add,
                &q.remove,
            );
            vodsmith_media::library::set_global_keywords(&now).map_err(media)?;
        }
        Some(id) => {
            let mut list = SeriesList::load_default().map_err(media)?;
            let old = list
                .get(id)
                .ok_or_else(|| ApiError::NotFound(format!("no series {id:?}")))?
                .keywords
                .clone();
            let now = changed(&old, &q.add, &q.remove);
            list.edit(id, |s| s.keywords = now).map_err(media)?;
        }
    }
    list_keywords_op(ListKeywordsParams { series: q.series })
}

/// The open project's keywords (global and its series') and where they are
/// said.
fn hits_of(
    st: &AppState,
    only: Option<&[String]>,
) -> Result<(Vec<String>, Vec<KeywordHit>), ApiError> {
    let p = st.shared.snapshot();
    let list = match only {
        Some(k) => keywords::merged([k]),
        None => crate::shorts::project_keywords(&st.shared, &p),
    };
    let db = st
        .cache
        .clone()
        .ok_or_else(|| ApiError::Internal("the analysis cache is unavailable".into()))?;
    let captions = keywords::timeline_captions(&p, &db).map_err(media)?;
    let hits = keywords::find_hits(&captions, &list);
    Ok((list, hits))
}

/// `keyword_hits`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeywordHitsParams {
    /// Look for these instead of the project's lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct HitView {
    pub keyword: String,
    /// Timeline time, H:MM:SS.mmm, and exact.
    pub t: String,
    pub t_ns: i64,
    pub end_ns: i64,
    pub said: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct KeywordCount {
    pub keyword: String,
    pub count: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct KeywordHitsResult {
    pub keywords: Vec<String>,
    pub counts: Vec<KeywordCount>,
    pub hits: Vec<HitView>,
}

fn clock(t: Ns) -> String {
    let ms = t.0.max(0) / 1_000_000;
    format!(
        "{}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

pub(crate) async fn keyword_hits_op(
    st: AppState,
    q: KeywordHitsParams,
) -> OpResult<KeywordHitsResult> {
    let revision = st.shared.revision();
    let st2 = st.clone();
    let (list, hits) = tokio::task::spawn_blocking(move || hits_of(&st2, q.keywords.as_deref()))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))??;
    let counts = list
        .iter()
        .map(|k| KeywordCount {
            keyword: k.clone(),
            count: hits.iter().filter(|h| &h.keyword == k).count(),
        })
        .collect();
    Ok(Reply {
        revision,
        data: KeywordHitsResult {
            keywords: list,
            counts,
            hits: hits
                .into_iter()
                .map(|h| HitView {
                    keyword: h.keyword,
                    t: clock(h.range.start),
                    t_ns: h.range.start.0,
                    end_ns: h.range.end.0,
                    said: h.said,
                })
                .collect(),
        },
    })
}

/// `suggest_keywords`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuggestKeywordsParams {
    /// How many at most (default 15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SuggestionView {
    pub keyword: String,
    pub count: usize,
    pub why: String,
}

pub(crate) async fn suggest_keywords_op(
    st: AppState,
    q: SuggestKeywordsParams,
) -> OpResult<Vec<SuggestionView>> {
    let revision = st.shared.revision();
    let st2 = st.clone();
    let found = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let p = st2.shared.snapshot();
        let known = crate::shorts::project_keywords(&st2.shared, &p);
        let db = st2
            .cache
            .clone()
            .ok_or_else(|| ApiError::Internal("the analysis cache is unavailable".into()))?;
        let captions = keywords::timeline_captions(&p, &db).map_err(media)?;
        Ok(keywords::suggest(
            &captions,
            &known,
            q.max.unwrap_or(15).clamp(1, 50),
        ))
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))??;
    Ok(Reply {
        revision,
        data: found
            .into_iter()
            .map(|s| SuggestionView {
                keyword: s.keyword,
                count: s.count,
                why: s.why.into(),
            })
            .collect(),
    })
}

/// `keyword_chapters`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeywordChaptersParams {
    /// Only these keywords; default the project's lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
    /// A chapter at every hit, not only the first of each keyword.
    #[serde(default)]
    pub every: bool,
    /// Seconds between chapters, and from existing ones (default 60; YouTube
    /// wants at least 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_gap_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

pub(crate) async fn keyword_chapters_op(
    st: AppState,
    q: KeywordChaptersParams,
) -> OpResult<WriteResult> {
    let gap = Ns(i64::from(q.min_gap_secs.unwrap_or(60).max(10)) * 1_000_000_000);
    let st2 = st.clone();
    let only = q.keywords.clone();
    let (_, hits) = tokio::task::spawn_blocking(move || hits_of(&st2, only.as_deref()))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))??;
    let every = q.every;
    write_op(&st, q.expected_revision, move |p| {
        let existing: Vec<Ns> = p
            .markers
            .iter()
            .filter(|m| m.kind == MarkerKind::Chapter)
            .map(|m| m.at)
            .collect();
        let points = keywords::chapter_points(&hits, every, gap, &existing);
        if points.is_empty() {
            return Err(ApiError::BadRequest(
                "no keyword is said where a chapter could go (none found, or all too close \
                 to other chapters)"
                    .into(),
            ));
        }
        Ok(EditCommand::Batch {
            commands: points
                .into_iter()
                .map(|(at, name)| EditCommand::AddMarker {
                    at,
                    name,
                    kind: MarkerKind::Chapter,
                })
                .collect(),
        })
    })
    .await
}

pub(crate) async fn keyword_hits(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, keyword_hits_op).await
}

pub(crate) async fn suggest_keywords(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, suggest_keywords_op).await
}

pub(crate) async fn keyword_chapters(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, keyword_chapters_op).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_remove_keep_order_and_ignore_case() {
        let list = vec!["Wurm".to_string(), "pull".to_string()];
        let now = changed(&list, &["Nagafen".into(), "wurm".into()], &["PULL".into()]);
        assert_eq!(now, ["Wurm", "Nagafen"]);
    }
}
