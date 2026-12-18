//! Several YouTube channels: each with its own sign-in, sharing the OAuth
//! client (and its quota) unless it brings its own.
//!
//! In the config folder:
//!
//! - `youtube-client.json`: the shared OAuth client, `youtube-quota.json`
//!   its quota ledger, `youtube-held.json` the held uploads (all channels);
//! - `youtube/channels.json`: the channel list and the default channel;
//! - `youtube/channels/<id>/token.json`: a channel's sign-in (0600), and
//!   `client.json` beside it for a channel with its own OAuth client;
//! - `youtube/quota/<client id>.json`: the ledger of such a client, shared
//!   by every channel that uses the same client.
//!
//! A setup from before channels (one `youtube-token.json`) is moved into
//! the list as the default channel by [`migrate`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::oauth::{self, Token};
use super::upload::Uploader;
use super::{Endpoints, Files, YtError, write_private};

/// One channel of the list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Channel {
    /// VODsmith's name for it: lowercase letters, digits, `-` and `_`.
    /// Series and projects choose a channel by it.
    pub id: String,
    /// The channel's name on YouTube.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The channel's YouTube id (`UC...`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    /// It has its own OAuth client (`client.json` in its folder) instead of
    /// the shared one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub own_client: bool,
}

impl Channel {
    /// `Main channel (main)`, or the id alone before the name is known.
    pub fn label(&self) -> String {
        match &self.title {
            Some(t) if !t.trim().is_empty() => format!("{t} ({})", self.id),
            _ => self.id.clone(),
        }
    }
}

/// `youtube/channels.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Registry {
    /// The channel used when a series or project names none.
    pub default: Option<String>,
    pub channels: Vec<Channel>,
}

/// `<config>/youtube`.
pub fn youtube_dir(config: &Path) -> PathBuf {
    config.join("youtube")
}

/// The folder of channel `id`.
pub fn channel_dir(config: &Path, id: &str) -> PathBuf {
    youtube_dir(config).join("channels").join(id)
}

impl Registry {
    pub fn path(config: &Path) -> PathBuf {
        youtube_dir(config).join("channels.json")
    }

    /// The list; `None` when there is none yet (one channel or none, the
    /// layout from before channels).
    pub fn read(config: &Path) -> Result<Option<Registry>, YtError> {
        let path = Registry::path(config);
        match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .map(Some)
                .map_err(|e| YtError::Invalid(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(YtError::Invalid(format!("{}: {e}", path.display()))),
        }
    }

    /// The list, empty when there is none or it cannot be read.
    pub fn load(config: &Path) -> Registry {
        Registry::read(config).ok().flatten().unwrap_or_default()
    }

    pub fn save(&self, config: &Path) -> Result<(), YtError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| YtError::Invalid(e.to_string()))?;
        write_private(&Registry::path(config), &bytes)
    }

    pub fn get(&self, id: &str) -> Option<&Channel> {
        self.channels.iter().find(|c| c.id == id)
    }

    /// The default channel: the one named so, else the first.
    pub fn default_channel(&self) -> Option<&Channel> {
        self.default
            .as_deref()
            .and_then(|d| self.get(d))
            .or_else(|| self.channels.first())
    }

    pub fn is_default(&self, id: &str) -> bool {
        self.default_channel().is_some_and(|c| c.id == id)
    }

    /// `base` made a free id of this list (`main`, `main-2`, ...).
    fn free_id(&self, base: &str) -> String {
        let base = slug(base);
        if self.get(&base).is_none() {
            return base;
        }
        (2..)
            .map(|n| format!("{base}-{n}"))
            .find(|id| self.get(id).is_none())
            .unwrap_or(base)
    }
}

/// `text` as a channel id: lowercase ASCII letters and digits, other runs
/// become one `-`; `channel` when nothing is left.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "channel".into()
    } else {
        out
    }
}

/// `id` is usable as given: it is its own slug.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && slug(id) == id
}

fn unknown(config: &Path, id: &str) -> YtError {
    let known: Vec<String> = Registry::load(config)
        .channels
        .into_iter()
        .map(|c| c.id)
        .collect();
    YtError::Invalid(format!(
        "no YouTube channel {id:?} (connected: {}); `vodsmith youtube channels` lists them",
        if known.is_empty() {
            "none".to_string()
        } else {
            known.join(", ")
        }
    ))
}

/// The shared client's id, when its file can be read.
fn shared_client_id(config: &Path) -> Option<String> {
    oauth::load_client(&Files::in_dir(config).client)
        .ok()
        .map(|c| c.client_id)
}

/// `client_id` as a file name.
fn file_name_of(client_id: &str) -> String {
    let s: String = client_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    s.trim_start_matches('.').to_string()
}

/// The files of channel `c`.
pub fn files_of(config: &Path, c: &Channel) -> Files {
    let legacy = Files::in_dir(config);
    let dir = channel_dir(config, &c.id);
    let (client, quota) = if c.own_client {
        let client = dir.join("client.json");
        // The ledger belongs to the client: channels with the same client
        // (the shared one too) count against one quota.
        let quota = match oauth::load_client(&client) {
            Ok(own) if Some(&own.client_id) != shared_client_id(config).as_ref() => {
                youtube_dir(config)
                    .join("quota")
                    .join(format!("{}.json", file_name_of(&own.client_id)))
            }
            _ => legacy.quota.clone(),
        };
        (client, quota)
    } else {
        (legacy.client.clone(), legacy.quota.clone())
    };
    Files {
        client,
        token: dir.join("token.json"),
        quota,
        held: legacy.held,
        config: config.to_path_buf(),
        channel: Some(c.id.clone()),
    }
}

/// The files of channel `id` in `config`, or of the default channel with
/// `None`. Without a channel list it is the one-channel layout.
pub fn resolve(config: &Path, id: Option<&str>) -> Result<Files, YtError> {
    let reg = Registry::read(config)?;
    match (id.map(str::trim).filter(|s| !s.is_empty()), reg) {
        (Some(id), Some(reg)) => reg
            .get(id)
            .map(|c| files_of(config, c))
            .ok_or_else(|| unknown(config, id)),
        (Some(id), None) => Err(unknown(config, id)),
        (None, Some(reg)) => Ok(reg
            .default_channel()
            .map(|c| files_of(config, c))
            .unwrap_or_else(|| Files::in_dir(config))),
        (None, None) => Ok(Files::in_dir(config)),
    }
}

/// Moves the sign-in of the one-channel layout (`youtube-token.json`) into
/// the channel list as its default channel, named after the channel (or
/// `main`). Nothing to do (`None`) without that file. Safe to run again.
pub fn migrate(config: &Path) -> Result<Option<String>, YtError> {
    let legacy = Files::in_dir(config).token;
    let Some(token) = oauth::load_token(&legacy) else {
        return Ok(None);
    };
    let mut reg = Registry::read(config)?.unwrap_or_default();
    let id = match reg
        .channels
        .iter()
        .find(|c| c.channel_id.is_some() && c.channel_id == token.channel_id)
    {
        Some(c) => c.id.clone(),
        // A list in use: an old sign-in left behind is not taken over.
        None if !reg.channels.is_empty() => return Ok(None),
        None => {
            let id = reg.free_id(token.channel_title.as_deref().unwrap_or("main"));
            reg.channels.push(Channel {
                id: id.clone(),
                title: token.channel_title.clone(),
                channel_id: token.channel_id.clone(),
                own_client: false,
            });
            id
        }
    };
    if reg.default.is_none() {
        reg.default = Some(id.clone());
    }
    reg.save(config)?;
    let dest = channel_dir(config, &id).join("token.json");
    if !dest.exists() {
        std::fs::create_dir_all(channel_dir(config, &id))
            .map_err(|e| YtError::Invalid(format!("{}: {e}", dest.display())))?;
        std::fs::rename(&legacy, &dest)
            .map_err(|e| YtError::Invalid(format!("moving {}: {e}", legacy.display())))?;
    }
    Ok(Some(id))
}

/// What [`add`] did.
#[derive(Clone, Debug)]
pub struct Added {
    pub channel: Channel,
    /// It was connected before (signed in again).
    pub reconnected: bool,
    /// The channel's name could not be read (it is looked up again later).
    pub lookup_error: Option<String>,
}

/// Adds the channel just signed in to (`token`): with its own OAuth client
/// (the file's bytes, already checked) or the shared one. Its name is
/// looked up on YouTube; `name` is VODsmith's id for it (else made from the
/// channel's name). Signing in again to a channel on the list replaces its
/// sign-in. The first channel becomes the default.
pub fn add(
    config: &Path,
    mut token: Token,
    own_client: Option<&[u8]>,
    name: Option<&str>,
    ep: Endpoints,
) -> Result<Added, YtError> {
    if let Some(n) = name
        && !valid_id(n)
    {
        return Err(YtError::Invalid(format!(
            "{n:?} is not a channel id: use lowercase letters, digits, - and _ (like {:?})",
            slug(n)
        )));
    }
    // Signed in to a channel first in a folder of its own, so its name can
    // be looked up with its own sign-in before it gets its id.
    let stage_id = format!(".new-{}-{}", std::process::id(), super::now());
    let stage = Channel {
        id: stage_id.clone(),
        own_client: own_client.is_some(),
        ..Channel::default()
    };
    let stage_dir = channel_dir(config, &stage_id);
    let io = |p: &Path, e: std::io::Error| YtError::Invalid(format!("{}: {e}", p.display()));
    std::fs::create_dir_all(&stage_dir).map_err(|e| io(&stage_dir, e))?;
    let result = (|| {
        token.channel_id = None;
        token.channel_title = None;
        if let Some(bytes) = own_client {
            write_private(&stage_dir.join("client.json"), bytes)?;
        }
        // After the client is in place: its quota ledger follows it.
        let files = files_of(config, &stage);
        oauth::save_token(&files.token, &token)?;
        let looked = Uploader::new(&files, ep).and_then(|u| u.channel());
        let (channel_id, title, lookup_error) = match looked {
            Ok((id, title)) => (Some(id), Some(title), None),
            Err(e) => (None, None, Some(e.to_string())),
        };
        let mut reg = Registry::read(config)?.unwrap_or_default();
        let same = reg
            .channels
            .iter()
            .position(|c| channel_id.is_some() && c.channel_id == channel_id)
            .or_else(|| name.and_then(|n| reg.channels.iter().position(|c| c.id == n)));
        let reconnected = same.is_some();
        let id = match same {
            Some(i) => reg.channels[i].id.clone(),
            None => reg.free_id(name.or(title.as_deref()).unwrap_or("main")),
        };
        let dir = channel_dir(config, &id);
        std::fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
        let staged = files_of(config, &stage);
        let mut t = oauth::load_token(&staged.token).unwrap_or(token.clone());
        t.channel_id = channel_id.clone();
        t.channel_title = title.clone();
        oauth::save_token(&dir.join("token.json"), &t)?;
        let client_file = dir.join("client.json");
        if own_client.is_some() {
            std::fs::rename(&staged.client, &client_file).map_err(|e| io(&client_file, e))?;
        } else if client_file.exists() {
            std::fs::remove_file(&client_file).map_err(|e| io(&client_file, e))?;
        }
        let channel = Channel {
            id: id.clone(),
            title: title.or_else(|| same.and_then(|i| reg.channels[i].title.clone())),
            channel_id: channel_id
                .or_else(|| same.and_then(|i| reg.channels[i].channel_id.clone())),
            own_client: own_client.is_some(),
        };
        match same {
            Some(i) => reg.channels[i] = channel.clone(),
            None => reg.channels.push(channel.clone()),
        }
        if reg.default.is_none() {
            reg.default = Some(id);
        }
        reg.save(config)?;
        Ok(Added {
            channel,
            reconnected,
            lookup_error,
        })
    })();
    remove_channel_files(&stage_dir);
    result
}

/// Removes a channel folder's own files, then the folder when empty.
fn remove_channel_files(dir: &Path) {
    for f in ["token.json", "client.json"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    let _ = std::fs::remove_dir(dir);
}

/// Makes `id` the default channel.
pub fn set_default(config: &Path, id: &str) -> Result<(), YtError> {
    let mut reg = Registry::read(config)?.unwrap_or_default();
    if reg.get(id).is_none() {
        return Err(unknown(config, id));
    }
    reg.default = Some(id.to_string());
    reg.save(config)
}

/// Forgets channel `id`: its sign-in and its own client go; the videos stay
/// on YouTube. The next channel becomes the default when it was.
pub fn remove(config: &Path, id: &str) -> Result<(), YtError> {
    let mut reg = Registry::read(config)?.unwrap_or_default();
    let Some(i) = reg.channels.iter().position(|c| c.id == id) else {
        return Err(unknown(config, id));
    };
    reg.channels.remove(i);
    if reg.default.as_deref() == Some(id) {
        reg.default = reg.channels.first().map(|c| c.id.clone());
    }
    reg.save(config)?;
    remove_channel_files(&channel_dir(config, id));
    Ok(())
}

/// Renames channel `old` to `new` (VODsmith's id; the channel on YouTube
/// keeps its name). Series and projects that chose `old` have to be
/// pointed at `new` by the caller.
pub fn rename(config: &Path, old: &str, new: &str) -> Result<(), YtError> {
    if !valid_id(new) {
        return Err(YtError::Invalid(format!(
            "{new:?} is not a channel id: use lowercase letters, digits, - and _ (like {:?})",
            slug(new)
        )));
    }
    let mut reg = Registry::read(config)?.unwrap_or_default();
    if reg.get(old).is_none() {
        return Err(unknown(config, old));
    }
    if old == new {
        return Ok(());
    }
    if reg.get(new).is_some() {
        return Err(YtError::Invalid(format!(
            "there is a channel {new:?} already"
        )));
    }
    let (from, to) = (channel_dir(config, old), channel_dir(config, new));
    if from.exists() {
        std::fs::rename(&from, &to)
            .map_err(|e| YtError::Invalid(format!("{}: {e}", to.display())))?;
    }
    for c in &mut reg.channels {
        if c.id == old {
            c.id = new.to_string();
        }
    }
    if reg.default.as_deref() == Some(old) {
        reg.default = Some(new.to_string());
    }
    reg.save(config)
}

/// Saves the name looked up for the channel of `files` in the list.
pub(crate) fn remember_title(files: &Files, channel_id: &str, title: &str) {
    let Some(id) = &files.channel else { return };
    let Ok(Some(mut reg)) = Registry::read(&files.config) else {
        return;
    };
    let Some(c) = reg.channels.iter_mut().find(|c| c.id == *id) else {
        return;
    };
    c.channel_id = Some(channel_id.to_string());
    c.title = Some(title.to_string());
    if let Err(e) = reg.save(&files.config) {
        tracing::warn!("saving the YouTube channel list: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(title: Option<&str>, id: Option<&str>) -> Token {
        Token {
            refresh_token: "refresh".into(),
            access_token: "access".into(),
            expires_at: super::super::now() + 3600,
            channel_id: id.map(Into::into),
            channel_title: title.map(Into::into),
            ..Token::default()
        }
    }

    #[test]
    fn ids_are_slugs() {
        assert_eq!(slug("Hammack J 2!"), "hammack-j-2");
        assert_eq!(slug("  "), "channel");
        assert_eq!(slug("main_ch"), "main_ch");
        assert!(valid_id("second-2"));
        assert!(!valid_id("Second"));
        assert!(!valid_id("a b"));
        assert!(!valid_id(""));
    }

    #[test]
    fn the_one_channel_setup_is_moved_into_the_list() {
        let t = tempfile::tempdir().unwrap();
        let config = t.path();
        let legacy = Files::in_dir(config);
        oauth::save_token(&legacy.token, &token(Some("My Channel"), Some("UC1"))).unwrap();

        assert_eq!(migrate(config).unwrap().as_deref(), Some("my-channel"));
        assert!(!legacy.token.exists(), "the old file moved");
        let reg = Registry::read(config).unwrap().unwrap();
        assert_eq!(reg.default.as_deref(), Some("my-channel"));
        assert_eq!(reg.channels[0].channel_id.as_deref(), Some("UC1"));
        let f = resolve(config, None).unwrap();
        assert_eq!(f.channel.as_deref(), Some("my-channel"));
        assert_eq!(f.client, legacy.client, "the shared client");
        assert_eq!(f.quota, legacy.quota, "and its quota");
        assert_eq!(
            oauth::load_token(&f.token).unwrap().refresh_token,
            "refresh"
        );
        // Again: nothing to do.
        assert_eq!(migrate(config).unwrap(), None);
        assert_eq!(Registry::read(config).unwrap().unwrap(), reg);
    }

    #[test]
    fn a_sign_in_without_a_name_becomes_main() {
        let t = tempfile::tempdir().unwrap();
        oauth::save_token(&Files::in_dir(t.path()).token, &token(None, None)).unwrap();
        assert_eq!(migrate(t.path()).unwrap().as_deref(), Some("main"));
    }

    #[test]
    fn without_a_list_the_one_channel_layout_is_used() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(resolve(t.path(), None).unwrap(), Files::in_dir(t.path()));
        let e = resolve(t.path(), Some("second")).unwrap_err().to_string();
        assert!(e.contains("no YouTube channel \"second\""), "{e}");
        assert_eq!(migrate(t.path()).unwrap(), None, "nothing to move");
    }

    #[test]
    fn channels_are_renamed_made_default_and_removed() {
        let t = tempfile::tempdir().unwrap();
        let config = t.path();
        let reg = Registry {
            default: Some("a".into()),
            channels: vec![
                Channel {
                    id: "a".into(),
                    ..Channel::default()
                },
                Channel {
                    id: "b".into(),
                    ..Channel::default()
                },
            ],
        };
        reg.save(config).unwrap();
        for id in ["a", "b"] {
            oauth::save_token(
                &channel_dir(config, id).join("token.json"),
                &token(None, None),
            )
            .unwrap();
        }
        set_default(config, "b").unwrap();
        assert!(Registry::load(config).is_default("b"));
        assert!(set_default(config, "zz").is_err());

        rename(config, "b", "second").unwrap();
        assert!(Registry::load(config).is_default("second"));
        assert!(channel_dir(config, "second").join("token.json").exists());
        assert!(rename(config, "a", "second").is_err(), "taken");
        assert!(rename(config, "a", "Not Valid").is_err());

        remove(config, "second").unwrap();
        let reg = Registry::load(config);
        assert_eq!(reg.channels.len(), 1);
        assert!(reg.is_default("a"), "the next one became the default");
        assert!(!channel_dir(config, "second").exists());
    }

    #[test]
    fn a_channel_with_its_own_client_has_that_clients_quota() {
        let t = tempfile::tempdir().unwrap();
        let config = t.path();
        let client =
            |id: &str| format!(r#"{{"installed":{{"client_id":"{id}","client_secret":"s"}}}}"#);
        std::fs::write(Files::in_dir(config).client, client("shared.apps")).unwrap();
        let own = Channel {
            id: "own".into(),
            own_client: true,
            ..Channel::default()
        };
        let dir = channel_dir(config, "own");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("client.json"), client("other/1.apps")).unwrap();
        let f = files_of(config, &own);
        assert_eq!(f.client, dir.join("client.json"));
        assert_eq!(
            f.quota,
            config.join("youtube/quota/other_1.apps.json"),
            "its client's own ledger"
        );
        // The same client as the shared one: the shared ledger.
        std::fs::write(dir.join("client.json"), client("shared.apps")).unwrap();
        assert_eq!(files_of(config, &own).quota, Files::in_dir(config).quota);
    }
}
