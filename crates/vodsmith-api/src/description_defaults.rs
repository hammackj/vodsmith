//! Default descriptions over MCP: the standing text and tags every video
//! gets on top of its own (`description_defaults`, `set_description_defaults`:
//! library tools, no episode needed). A series' own text replaces the global
//! one; tags from both are added. See `vodsmith_core::outputs::description`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_media::series::SeriesList;

use crate::server::ApiError;

fn media(e: vodsmith_media::MediaError) -> ApiError {
    match e {
        vodsmith_media::MediaError::Invalid(m) => ApiError::BadRequest(m),
        e => ApiError::Internal(e.to_string()),
    }
}

/// `description_defaults`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListDefaultsParams {
    /// Only this series (id); default every series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DefaultText {
    /// `None` when unset (for a series: the global text is used).
    pub text: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SeriesDefaults {
    pub series: String,
    #[serde(flatten)]
    pub defaults: DefaultText,
}

#[derive(Clone, Debug, Serialize)]
pub struct DescriptionDefaults {
    /// Every video's, unless its series has its own text.
    pub global: DefaultText,
    pub series: Vec<SeriesDefaults>,
}

pub(crate) fn description_defaults_op(
    q: ListDefaultsParams,
) -> Result<DescriptionDefaults, ApiError> {
    let list = SeriesList::load_default().map_err(media)?;
    let series = list
        .series
        .iter()
        .filter(|s| q.series.as_deref().is_none_or(|id| id == s.id))
        .map(|s| SeriesDefaults {
            series: s.id.clone(),
            defaults: DefaultText {
                text: s.default_description.clone(),
                tags: s.default_tags.clone(),
            },
        })
        .collect();
    let (text, tags) = vodsmith_media::library::default_description();
    Ok(DescriptionDefaults {
        global: DefaultText { text, tags },
        series,
    })
}

/// `set_description_defaults`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetDefaultsParams {
    /// The series to change; default the global defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    /// The new text (placeholders as in title patterns); empty clears it.
    /// Left out: unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The new tag list (replaces the old one); empty clears it. Left out:
    /// unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

pub(crate) fn set_description_defaults_op(
    q: SetDefaultsParams,
) -> Result<DescriptionDefaults, ApiError> {
    if q.text.is_none() && q.tags.is_none() {
        return Err(ApiError::BadRequest("give `text` and/or `tags`".into()));
    }
    let clean = |t: &str| Some(t.trim().to_string()).filter(|t| !t.is_empty());
    match &q.series {
        None => {
            let (old_text, old_tags) = vodsmith_media::library::default_description();
            let text = match &q.text {
                Some(t) => clean(t),
                None => old_text,
            };
            let tags = q.tags.clone().unwrap_or(old_tags);
            vodsmith_media::library::set_default_description(text.as_deref(), &tags)
                .map_err(media)?;
        }
        Some(id) => {
            let mut list = SeriesList::load_default().map_err(media)?;
            if list.get(id).is_none() {
                return Err(ApiError::NotFound(format!("no series {id:?}")));
            }
            list.edit(id, |s| {
                if let Some(t) = &q.text {
                    s.default_description = clean(t);
                }
                if let Some(tags) = &q.tags {
                    s.default_tags = vodsmith_core::outputs::description::merge_tags([&tags[..]]);
                }
            })
            .map_err(media)?;
        }
    }
    description_defaults_op(ListDefaultsParams { series: q.series })
}
