//! The Nox board sync's settings: the `nox` block of
//! `settings.json` in the config directory.
//!
//! ```json
//! "nox": {
//!   "url": "https://nox.example.com",
//!   "board": "YouTube",
//!   "ready_column": "Ready To Edit",
//!   "editing_column": "Editing",
//!   "processing_column": "Processing",
//!   "owner_columns": ["Scheduled"],
//!   "placeholders": ["XXX", "???", "TBD", "?"],
//!   "new_card_title": "XXX - {series} - {episode}",
//!   "waiting_label": "Waiting Scheduling",
//!   "upload_clears": ["Uploading"],
//!   "system_roots": false
//! }
//! ```
//!
//! Only `url` is needed: without it the sync is off. Every other key has
//! the default shown. The older top-level `nox_url` and `nox_board` keys
//! are still read when the block does not set them.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::rules::Stage;

/// The names on the board VODsmith works with: its columns, labels and the
/// title of a new episode's card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Names {
    /// The workflow columns VODsmith moves a card through, in order. A card
    /// in another column (a game's, the Backlog) counts as before the first.
    pub ready_column: String,
    pub editing_column: String,
    pub processing_column: String,
    /// Columns that belong to the owner once a card reaches them: VODsmith
    /// never moves a card out of them.
    pub owner_columns: Vec<String>,
    /// Subtitles that mean "not named yet" on a card title
    /// (`XXX - Series - 8`).
    pub placeholders: Vec<String>,
    /// The title of a new card for an episode without a subtitle yet;
    /// `{series}` and `{episode}` are filled in.
    pub new_card_title: String,
    /// The label of a card whose video is on YouTube, waiting for the owner
    /// to schedule it in Studio.
    pub waiting_label: String,
    /// Labels an uploaded card loses on top of the stage labels (the
    /// owner's "Uploading" while it was going up).
    pub upload_clears: Vec<String>,
}

impl Default for Names {
    fn default() -> Self {
        Names {
            ready_column: "Ready To Edit".into(),
            editing_column: "Editing".into(),
            processing_column: "Processing".into(),
            owner_columns: vec!["Scheduled".into()],
            placeholders: ["XXX", "???", "TBD", "?"].map(String::from).to_vec(),
            new_card_title: "XXX - {series} - {episode}".into(),
            waiting_label: "Waiting Scheduling".into(),
            upload_clears: vec!["Uploading".into()],
        }
    }
}

impl Names {
    /// The column of `stage`.
    pub fn column(&self, stage: Stage) -> &str {
        match stage {
            Stage::ReadyToEdit => &self.ready_column,
            Stage::Editing => &self.editing_column,
            Stage::Processing => &self.processing_column,
        }
    }

    /// The stage columns, in order.
    pub fn stages(&self) -> [&str; 3] {
        [
            &self.ready_column,
            &self.editing_column,
            &self.processing_column,
        ]
    }

    /// The labels an uploaded card loses: the stage labels and
    /// [`Names::upload_clears`].
    pub fn before_upload_labels(&self) -> Vec<&str> {
        let mut out = self.stages().to_vec();
        out.extend(self.upload_clears.iter().map(String::as_str));
        out
    }

    /// A new episode card's title.
    pub fn new_card_title(&self, series: &str, episode: u32) -> String {
        self.new_card_title
            .replace("{series}", series)
            .replace("{episode}", &episode.to_string())
    }
}

/// The `nox` settings block.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoxSettings {
    /// The server (`https://nox.example.com`); `None`: the sync is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The board of the video cards, by name or id; `YouTube` when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
    /// Trust the system's CA roots when no CA is pinned (a server with a
    /// public certificate) instead of refusing to connect.
    pub system_roots: bool,
    #[serde(flatten)]
    pub names: Names,
}

impl NoxSettings {
    /// The settings from `settings.json`; the defaults when it has none or
    /// cannot be read.
    pub fn load() -> NoxSettings {
        let block = vodsmith_media::library::setting("nox");
        let legacy = |k: &str| {
            vodsmith_media::library::setting(k)
                .and_then(|v| v.as_str().map(String::from))
                .filter(|s| !s.trim().is_empty())
        };
        Self::from_values(block, legacy("nox_url"), legacy("nox_board"))
    }

    fn from_values(
        block: Option<serde_json::Value>,
        legacy_url: Option<String>,
        legacy_board: Option<String>,
    ) -> NoxSettings {
        let mut s: NoxSettings = block
            .and_then(|v| match serde_json::from_value(v) {
                Ok(s) => Some(s),
                Err(e) => {
                    tracing::warn!("nox: the `nox` settings are not valid: {e}");
                    None
                }
            })
            .unwrap_or_default();
        s.url = s
            .url
            .filter(|u| !u.trim().is_empty())
            .or(legacy_url)
            .map(|u| u.trim().trim_end_matches('/').to_string());
        s.board = s.board.filter(|b| !b.trim().is_empty()).or(legacy_board);
        s
    }

    /// The board's name or id.
    pub fn board(&self) -> &str {
        self.board.as_deref().unwrap_or("YouTube")
    }
}

/// Where the Nox service token is kept (mode 0600).
pub fn token_path() -> Option<PathBuf> {
    vodsmith_media::library::config_dir().map(|d| d.join("nox-token"))
}

/// The Nox server's pinned CA certificate (`vodsmith nox trust` writes it).
pub fn ca_path() -> Option<PathBuf> {
    vodsmith_media::library::config_dir().map(|d| d.join("nox-ca.pem"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn no_url_means_off_and_the_names_default_to_the_documented_board() {
        let s = NoxSettings::from_values(None, None, None);
        assert_eq!(s.url, None);
        assert_eq!(s.board(), "YouTube");
        assert_eq!(s.names, Names::default());
        assert_eq!(s.names.stages(), ["Ready To Edit", "Editing", "Processing"]);
        assert_eq!(s.names.new_card_title("Series", 8), "XXX - Series - 8");
        assert_eq!(
            s.names.before_upload_labels(),
            ["Ready To Edit", "Editing", "Processing", "Uploading"]
        );
    }

    #[test]
    fn the_block_sets_the_names_and_the_old_keys_still_count() {
        let s = NoxSettings::from_values(
            Some(json!({
                "url": "https://nox.example.com/",
                "editing_column": "Cutting",
                "new_card_title": "TBD: {series} #{episode}",
            })),
            Some("https://old.example.com".into()),
            Some("Videos".into()),
        );
        assert_eq!(s.url.as_deref(), Some("https://nox.example.com"));
        assert_eq!(s.board(), "Videos", "the old key, the block has none");
        assert_eq!(s.names.column(Stage::Editing), "Cutting");
        assert_eq!(s.names.column(Stage::Processing), "Processing");
        assert_eq!(s.names.new_card_title("S", 2), "TBD: S #2");
        let old = NoxSettings::from_values(None, Some("http://h".into()), None);
        assert_eq!(old.url.as_deref(), Some("http://h"));
    }

    #[test]
    fn a_broken_block_counts_as_none() {
        let s = NoxSettings::from_values(Some(json!({"owner_columns": 3})), None, None);
        assert_eq!(s, NoxSettings::default());
    }
}
