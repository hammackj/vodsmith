//! Uploading to YouTube with the Data API v3.
//!
//! - [`oauth`]: the one-time browser sign-in (an installed app with a
//!   loopback redirect and PKCE). It keeps a refresh token in
//!   `<config>/youtube-token.json` (mode 0600); the access tokens it mints
//!   last an hour and are refreshed as needed.
//! - [`quota`]: the daily quota ledger. The API has no call that reports
//!   the quota left, so VODsmith counts what it spends
//!   (`<config>/youtube-quota.json`) by the API's day, which starts at
//!   midnight Pacific time.
//! - [`upload`]: a resumable upload of the rendered video, then its
//!   thumbnail. Where an upload got to is kept in the project's
//!   `.vodsmith/youtube.json`, so a dropped connection or a restart carries on
//!   from the last confirmed byte.
//!
//! The OAuth client is the user's own Google Cloud project: its
//! `client_secret_*.json` (type "Desktop app") goes in
//! `<config>/youtube-client.json`.

pub mod channel;
pub mod held;
pub mod oauth;
pub mod quota;
pub mod upload;

use std::path::{Path, PathBuf};

/// The HTTP client the calls take.
pub use reqwest::blocking::Client as Http;

/// Why a YouTube call failed.
#[derive(Debug, thiserror::Error)]
pub enum YtError {
    #[error("YouTube: {0}")]
    Http(String),
    #[error("YouTube answered {status}: {message}")]
    Status {
        status: u16,
        message: String,
        /// The API's error reason (`quotaExceeded`, `uploadLimitExceeded`).
        reason: Option<String>,
    },
    #[error("YouTube: {0}")]
    Invalid(String),
    #[error(
        "not connected to YouTube: put the OAuth client in {client} and run `vodsmith youtube connect`"
    )]
    NotConnected { client: String },
    #[error(
        "not enough YouTube quota left today: {remaining} of {limit} units left, {needed} needed; it resets at {resets}"
    )]
    Quota {
        remaining: u32,
        limit: u32,
        needed: u32,
        resets: String,
    },
    /// Today's `videos.insert` calls are used up (counted by VODsmith, or
    /// YouTube said `quotaExceeded` to one).
    #[error(
        "no YouTube uploads left today: all {limit} video inserts are used; they reset at {resets}"
    )]
    UploadQuota { limit: u32, resets: String },
    #[error("the upload was cancelled; it carries on from where it stopped next time")]
    Cancelled,
    /// YouTube forgot the unfinished upload's session (a week old, or
    /// cancelled on its side). The session is dropped, so the next upload
    /// starts a new one.
    #[error("the upload session expired; upload again to start a new one")]
    SessionExpired,
    /// The unfinished upload's session was started with other settings
    /// (`what`), which a resumed session cannot change.
    #[error(
        "the unfinished upload was started with another {what}, which resuming it cannot change; \
         upload again (`--again`, or Upload again) to start a new session"
    )]
    SessionChanged { what: String },
    /// The project's upload history (`youtube.json`) is there but cannot be
    /// read or parsed, so whether the video went up already is unknown.
    /// Nothing is sent and the file is left as it is; upload again sets it
    /// aside (as `<file>.damaged`) and starts a new upload.
    #[error(
        "the upload history {path} cannot be read ({error}), so it is unknown whether this \
         project went up already; fix or remove the file, or upload again (`--again`, or \
         Start over) to set it aside as {path}.damaged and start a new upload"
    )]
    DamagedHistory { path: String, error: String },
}

impl YtError {
    /// Today's quota cannot take it (counted by VODsmith, or YouTube said
    /// `quotaExceeded`): it can go up after the reset.
    pub fn is_quota(&self) -> bool {
        matches!(self, YtError::Quota { .. } | YtError::UploadQuota { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            YtError::Status { reason, .. } => reason.as_deref(),
            _ => None,
        }
    }
}

pub(crate) fn http_err(e: reqwest::Error) -> YtError {
    YtError::Http(e.to_string())
}

/// Where the API lives (tests point these at a local server).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    pub auth: String,
    pub token: String,
    /// `…/upload/youtube/v3`.
    pub upload: String,
    /// `…/youtube/v3`.
    pub api: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            auth: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            upload: "https://www.googleapis.com/upload/youtube/v3".into(),
            api: "https://www.googleapis.com/youtube/v3".into(),
        }
    }
}

/// The files of the YouTube setup, all in the config folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Files {
    /// The OAuth client (`client_secret_*.json` from Google Cloud).
    pub client: PathBuf,
    /// The refresh token (0600).
    pub token: PathBuf,
    /// The quota ledger.
    pub quota: PathBuf,
    /// Uploads waiting for the next quota day ([`held`]).
    pub held: PathBuf,
}

impl Files {
    pub fn in_dir(dir: &Path) -> Files {
        Files {
            client: dir.join("youtube-client.json"),
            token: dir.join("youtube-token.json"),
            quota: dir.join("youtube-quota.json"),
            held: dir.join("youtube-held.json"),
        }
    }

    /// In `<config>` (`VODSMITH_CONFIG_DIR` or `~/.config/vodsmith`).
    pub fn default_files() -> Option<Files> {
        vodsmith_media::library::config_dir().map(|d| Files::in_dir(&d))
    }
}

/// The setup and today's quota, for `youtube_status` and the editor.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Overview {
    /// The OAuth client file is in place.
    pub client: bool,
    /// Signed in (a refresh token is stored).
    pub connected: bool,
    pub channel: Option<String>,
    pub quota: quota::Status,
}

pub fn overview(files: &Files) -> Overview {
    let token = oauth::load_token(&files.token);
    Overview {
        client: files.client.is_file(),
        connected: token.is_some(),
        channel: token.and_then(|t| t.channel_title),
        quota: quota::Ledger::load(&files.quota).status(now()),
    }
}

/// The signed-in channel's name. When the saved sign-in has none yet (the
/// lookup failed at sign-in, e.g. the API was not enabled then), it is
/// looked up (`channels.list`, 1 unit) and saved. `Ok(None)` when not
/// signed in.
pub fn fill_channel(files: &Files, ep: Endpoints) -> Result<Option<String>, YtError> {
    let Some(saved) = oauth::load_token(&files.token) else {
        return Ok(None);
    };
    if let Some(title) = &saved.channel_title {
        return Ok(Some(title.clone()));
    }
    let (id, title) = upload::Uploader::new(files, ep)?.channel()?;
    // The lookup may have refreshed the access token: build on what is
    // saved now.
    let mut t = oauth::load_token(&files.token).unwrap_or(saved);
    t.channel_id = Some(id);
    t.channel_title = Some(title.clone());
    oauth::save_token(&files.token, &t)?;
    Ok(Some(title))
}

pub(crate) fn overview_op() -> Result<Overview, crate::server::ApiError> {
    let files = Files::default_files()
        .ok_or_else(|| crate::server::ApiError::BadRequest("no config folder".into()))?;
    Ok(overview(&files))
}

/// Writes `bytes` readable by the file's owner only (mode 0600; tokens), atomically.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), YtError> {
    crate::private_fs::write_private_atomic(path, bytes)
        .map_err(|e| YtError::Invalid(format!("{}: {e}", path.display())))
}

/// Unix seconds now.
pub(crate) use vodsmith_core::time::unix_secs_i64 as now;

/// The API's error: `(message, reason)` from `{"error": {"message",
/// "errors": [{"reason"}]}}`, else the body.
pub(crate) fn api_error(status: u16, body: &str) -> YtError {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let err = &v["error"];
    let message = err["message"]
        .as_str()
        .or_else(|| err.as_str())
        .or_else(|| v["error_description"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| body.chars().take(300).collect());
    let reason = err["errors"][0]["reason"]
        .as_str()
        .or_else(|| err["status"].as_str())
        .map(str::to_string);
    YtError::Status {
        status,
        message,
        reason,
    }
}

#[cfg(test)]
pub(crate) mod fake;
