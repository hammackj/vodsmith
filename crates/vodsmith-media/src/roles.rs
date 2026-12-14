//! Audio track roles and remembered defaults.
//!
//! The layout signature is the ordered list of stream titles (when every
//! stream has one), else the stream count. The mapping is stored in
//! `~/.config/vodsmith/track-roles.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::model::{Asset, AudioRole};

use crate::error::{MediaError, Result};
use crate::probe::ProbeResult;

/// Signature of an audio layout.
pub fn layout_signature(probe: &ProbeResult) -> String {
    signature(probe.audio.iter().map(|a| a.title.as_deref()))
}

/// [`layout_signature`] of a recording already in a project: the
/// same text as when it was probed, so remembered roles apply to the next
/// recording with this layout.
pub fn asset_layout_signature(asset: &Asset) -> String {
    signature(asset.audio.iter().map(|a| a.title.as_deref()))
}

fn signature<'a>(titles: impl ExactSizeIterator<Item = Option<&'a str>>) -> String {
    let n = titles.len();
    let titles: Option<Vec<&str>> = titles
        .map(|t| t.map(str::trim).filter(|t| !t.is_empty()))
        .collect();
    match titles {
        Some(t) if !t.is_empty() => format!("titles:{}", t.join("\u{1f}")),
        _ => format!("count:{n}"),
    }
}

/// Role for one title by the heuristic, `None` when nothing matches.
fn role_for_title(title: &str) -> Option<AudioRole> {
    let t = title.to_lowercase();
    if t.contains("mic") || t.contains("voice") {
        Some(AudioRole::Mic)
    } else if t.contains("game") {
        Some(AudioRole::Game)
    } else if t.contains("music") {
        Some(AudioRole::Music)
    } else if t.contains("mix") {
        Some(AudioRole::Mix)
    } else if t.contains("discord") {
        Some(AudioRole::Other)
    } else {
        None
    }
}

fn heuristic(probe: &ProbeResult) -> Vec<AudioRole> {
    let guessed: Vec<Option<AudioRole>> = probe
        .audio
        .iter()
        .map(|a| a.title.as_deref().and_then(role_for_title))
        .collect();
    if guessed.iter().any(Option::is_some) {
        guessed
            .into_iter()
            .map(|r| r.unwrap_or(AudioRole::Unused))
            .collect()
    } else {
        (0..probe.audio.len())
            .map(|i| {
                if i == 0 {
                    AudioRole::Mix
                } else {
                    AudioRole::Unused
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    layouts: BTreeMap<String, Vec<AudioRole>>,
}

#[derive(Clone, Debug)]
pub struct RoleDefaults {
    path: Option<PathBuf>,
    stored: Stored,
}

impl RoleDefaults {
    /// `~/.config/vodsmith/track-roles.json` (platform config dir), or
    /// `$VODSMITH_CONFIG_DIR/track-roles.json` when that variable is set
    /// (tests, portable setups).
    pub fn default_path() -> Option<PathBuf> {
        crate::dirs::config_dir().map(|d| d.join("track-roles.json"))
    }

    /// In-memory only; `remember` does not touch disk.
    pub fn in_memory() -> RoleDefaults {
        RoleDefaults {
            path: None,
            stored: Stored::default(),
        }
    }

    /// Loads from `path`; a missing file is an empty set of defaults.
    pub fn load(path: &Path) -> Result<RoleDefaults> {
        let stored = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::default(),
            Err(e) => return Err(MediaError::io(path, e)),
        };
        Ok(RoleDefaults {
            path: Some(path.to_owned()),
            stored,
        })
    }

    pub fn load_default() -> Result<RoleDefaults> {
        match Self::default_path() {
            Some(p) => Self::load(&p),
            None => Ok(Self::in_memory()),
        }
    }

    /// Reads the file again, so roles remembered by another process (the
    /// command line, an agent) are seen by a long-running editor. A no-op for
    /// in-memory defaults; an unreadable file keeps what is loaded.
    pub fn reload(&mut self) {
        if let Some(path) = &self.path
            && let Ok(fresh) = RoleDefaults::load(path)
        {
            self.stored = fresh.stored;
        }
    }

    /// Saved mapping if the layout signature matches, else the heuristic.
    pub fn suggest(&self, probe: &ProbeResult) -> Vec<AudioRole> {
        self.suggest_with_source(probe).0
    }

    /// [`suggest`](Self::suggest), plus whether the roles were remembered from
    /// an earlier add (`true`) or come from the heuristic (`false`).
    pub fn suggest_with_source(&self, probe: &ProbeResult) -> (Vec<AudioRole>, bool) {
        match self.stored.layouts.get(&layout_signature(probe)) {
            Some(r) if r.len() == probe.audio.len() => (r.clone(), true),
            _ => (heuristic(probe), false),
        }
    }

    /// Remembers `roles` for this layout and saves (atomically) when backed
    /// by a file.
    pub fn remember(&mut self, probe: &ProbeResult, roles: &[AudioRole]) -> Result<()> {
        self.stored
            .layouts
            .insert(layout_signature(probe), roles.to_vec());
        self.save()
    }

    /// The roles remembered for this recording's layout, if any.
    pub fn remembered_for_asset(&self, asset: &Asset) -> Option<Vec<AudioRole>> {
        self.stored
            .layouts
            .get(&asset_layout_signature(asset))
            .filter(|r| r.len() == asset.audio.len())
            .cloned()
    }

    /// [`remember`](Self::remember) for a recording in the project: its
    /// current roles become the default for recordings with this layout.
    pub fn remember_asset(&mut self, asset: &Asset) -> Result<()> {
        let roles: Vec<AudioRole> = asset.audio.iter().map(|a| a.role).collect();
        self.stored
            .layouts
            .insert(asset_layout_signature(asset), roles);
        self.save()
    }

    fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        crate::library::write_atomic(path, &serde_json::to_vec_pretty(&self.stored)?)
    }
}

/// The role names, as `--roles` and the API take them.
pub const ROLE_NAMES: [&str; 6] = ["mix", "mic", "game", "music", "other", "unused"];

/// A role by name (`mix`, `mic`, `game`, `music`, `other`, `unused`; case
/// and surrounding spaces ignored).
pub fn parse_role(name: &str) -> Option<AudioRole> {
    Some(match name.trim().to_lowercase().as_str() {
        "mix" => AudioRole::Mix,
        "mic" => AudioRole::Mic,
        "game" => AudioRole::Game,
        "music" => AudioRole::Music,
        "other" => AudioRole::Other,
        "unused" => AudioRole::Unused,
        _ => return None,
    })
}

/// The roles of a recording's audio streams in order (`--roles mix,mic,game`,
/// the API's `roles` list). The error names the 1-based position of the
/// first empty or unknown name.
pub fn parse_role_list<'a>(
    names: impl IntoIterator<Item = &'a str>,
) -> std::result::Result<Vec<AudioRole>, String> {
    names
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let at = i + 1;
            if name.trim().is_empty() {
                return Err(format!(
                    "empty role at position {at} (expected e.g. mix,mic,game)"
                ));
            }
            parse_role(name).ok_or_else(|| {
                format!(
                    "unknown role {:?} at position {at} (expected one of: {})",
                    name.trim(),
                    ROLE_NAMES.join(", ")
                )
            })
        })
        .collect()
}

/// `suggest_roles(probe)` against the user's saved defaults.
pub fn suggest_roles(probe: &ProbeResult) -> Vec<AudioRole> {
    match RoleDefaults::load_default() {
        Ok(d) => d.suggest(probe),
        Err(e) => {
            tracing::warn!("ignoring unreadable track-roles.json: {e}");
            heuristic(probe)
        }
    }
}

/// Saves `roles` as the default for this layout in the user's config.
pub fn remember(probe: &ProbeResult, roles: &[AudioRole]) -> Result<()> {
    RoleDefaults::load_default()?.remember(probe, roles)
}

/// Key under which a transcript records which audio stream it was made from.
const MIC_STAMP: &str = "mic_stream";

/// Notes in a transcript's cached JSON which audio stream (the mic) it was
/// made from, so a later change of the mic role shows as out of date.
/// The transcript reader ignores the extra key. Unparseable input
/// is returned unchanged.
pub fn stamp_mic(json: Vec<u8>, stream: u32) -> Vec<u8> {
    match serde_json::from_slice::<serde_json::Value>(&json) {
        Ok(serde_json::Value::Object(mut o)) => {
            o.insert(MIC_STAMP.into(), stream.into());
            serde_json::to_vec(&o).unwrap_or(json)
        }
        _ => json,
    }
}

/// The stream a cached transcript was made from; `None` for a transcript
/// from before this was recorded.
pub fn stamped_mic(json: &[u8]) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    u32::try_from(v.get(MIC_STAMP)?.as_u64()?).ok()
}

/// The stream number of a proxy `audio_<n>.wav`.
pub fn stream_of_wav(wav: &Path) -> Option<u32> {
    wav.file_stem()?
        .to_str()?
        .strip_prefix("audio_")?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::ProbeAudio;
    use vodsmith_core::time::Ns;

    fn probe(titles: &[Option<&str>]) -> ProbeResult {
        ProbeResult {
            container: "x".into(),
            duration: Ns(0),
            video: None,
            audio: titles
                .iter()
                .enumerate()
                .map(|(i, t)| ProbeAudio {
                    index: i as u32,
                    codec: "aac".into(),
                    channels: 2,
                    sample_rate: 48_000,
                    title: t.map(str::to_string),
                    language: None,
                })
                .collect(),
            recorded_at: None,
        }
    }

    use AudioRole::*;

    #[test]
    fn obs_layout_heuristic() {
        let p = probe(&[
            Some("Mix"),
            Some("Music"),
            Some("Game"),
            Some("Voice"),
            Some("Discord"),
        ]);
        assert_eq!(
            RoleDefaults::in_memory().suggest(&p),
            [Mix, Music, Game, Mic, Other]
        );
        let p = probe(&[Some("Desktop MIC"), Some("GAME")]);
        assert_eq!(RoleDefaults::in_memory().suggest(&p), [Mic, Game]);
    }

    #[test]
    fn unknown_layout_default() {
        let p = probe(&[None, None, None]);
        assert_eq!(RoleDefaults::in_memory().suggest(&p), [Mix, Unused, Unused]);
        let p = probe(&[Some("Track 1"), Some("Track 2")]);
        assert_eq!(RoleDefaults::in_memory().suggest(&p), [Mix, Unused]);
        assert!(RoleDefaults::in_memory().suggest(&probe(&[])).is_empty());
    }

    #[test]
    fn saved_mapping_wins_and_persists() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("sub/track-roles.json");
        let p = probe(&[Some("Mix"), Some("Game"), Some("Voice")]);
        let mut r = RoleDefaults::load(&path).unwrap();
        assert_eq!(r.suggest(&p), [Mix, Game, Mic]);
        r.remember(&p, &[Mix, Unused, Mic]).unwrap();
        assert_eq!(r.suggest(&p), [Mix, Unused, Mic]);
        // New process: reload from disk.
        let r2 = RoleDefaults::load(&path).unwrap();
        assert_eq!(r2.suggest(&p), [Mix, Unused, Mic]);
        // A different layout is unaffected.
        let other = probe(&[Some("Mix"), Some("Game")]);
        assert_eq!(r2.suggest(&other), [Mix, Game]);
        assert!(crate::library::no_temp_files(path.parent().unwrap()));
    }

    #[test]
    fn role_lists_parse_and_name_the_bad_position() {
        assert_eq!(
            parse_role_list(" Mix,mic ,GAME".split(',')),
            Ok(vec![Mix, Mic, Game])
        );
        let empty = parse_role_list("mix,,game".split(',')).unwrap_err();
        assert!(empty.contains("empty role at position 2"), "{empty}");
        let unknown = parse_role_list(["mic", "voice"]).unwrap_err();
        assert!(unknown.contains("\"voice\" at position 2"), "{unknown}");
        assert!(ROLE_NAMES.iter().all(|n| parse_role(n).is_some()));
    }

    #[test]
    fn untitled_layouts_key_on_count() {
        let mut r = RoleDefaults::in_memory();
        r.remember(&probe(&[None, None]), &[Game, Mic]).unwrap();
        assert_eq!(r.suggest(&probe(&[None, None])), [Game, Mic]);
        assert_eq!(
            r.suggest(&probe(&[None, None, None])),
            [Mix, Unused, Unused]
        );
    }

    #[test]
    fn remembering_an_asset_applies_to_the_next_probe() {
        use vodsmith_core::model::AudioStreamInfo;
        let p = probe(&[Some("Mix"), Some("Game"), Some("Voice")]);
        let asset = Asset {
            audio: p
                .audio
                .iter()
                .zip([Unused, Game, Mic])
                .map(|(a, role)| AudioStreamInfo {
                    index: a.index,
                    title: a.title.clone(),
                    channels: a.channels,
                    sample_rate: a.sample_rate,
                    role,
                })
                .collect(),
            ..vodsmith_core::testutil::project_with_assets().assets[0].clone()
        };
        assert_eq!(asset_layout_signature(&asset), layout_signature(&p));
        let mut r = RoleDefaults::in_memory();
        r.remember_asset(&asset).unwrap();
        assert_eq!(r.suggest_with_source(&p), (vec![Unused, Game, Mic], true));
        // Untitled streams key on the count, as for a probe.
        let q = probe(&[None, None]);
        let mut untitled = asset.clone();
        untitled.audio.truncate(2);
        for a in &mut untitled.audio {
            a.title = None;
        }
        assert_eq!(asset_layout_signature(&untitled), layout_signature(&q));
    }

    #[test]
    fn the_mic_stamp_round_trips_and_stays_readable() {
        let json = br#"{"model":"m","language":"en","segments":[]}"#.to_vec();
        assert_eq!(stamped_mic(&json), None);
        let stamped = stamp_mic(json, 3);
        assert_eq!(stamped_mic(&stamped), Some(3));
        let t = crate::transcript::Transcript::from_json(&stamped).unwrap();
        assert_eq!(t.model, "m");
        assert_eq!(stamp_mic(b"nope".to_vec(), 1), b"nope");
        assert_eq!(stream_of_wav(Path::new("/x/audio_4.wav")), Some(4));
        assert_eq!(stream_of_wav(Path::new("/x/video.wav")), None);
    }

    #[test]
    fn reload_sees_roles_remembered_by_another_process() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("track-roles.json");
        let p = probe(&[Some("Mix"), Some("Game")]);
        let mut mine = RoleDefaults::load(&path).unwrap();
        RoleDefaults::load(&path)
            .unwrap()
            .remember(&p, &[Unused, Mic])
            .unwrap();
        assert_eq!(mine.suggest(&p), [Mix, Game], "not yet seen");
        mine.reload();
        assert_eq!(mine.suggest(&p), [Unused, Mic]);
        // In-memory defaults ignore it.
        let mut mem = RoleDefaults::in_memory();
        mem.reload();
        assert_eq!(mem.suggest(&p), [Mix, Game]);
    }
}
