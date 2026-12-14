//! Per-user gain presets and role defaults, stored in
//! `~/.config/vodsmith/gain-presets.json` beside `track-roles.json`.
//!
//! - The built-in presets ("Lower music" ×0.55, "Voice boost" +1 dB) can be
//!   edited; an edit is kept as an override and "reset" removes it.
//! - Users add their own presets (name and gain).
//! - Role defaults give a track a starting gain when it is created for a
//!   role. They are off until set.
//! - A role can also start muted (a Discord stream, say), as OBS's Mix
//!   always does.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::edit::MAX_TRACK_GAIN;
use vodsmith_core::gain::{self, GainPreset};
use vodsmith_core::model::AudioRole;

use crate::error::{MediaError, Result};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RoleGain {
    role: AudioRole,
    gain: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    /// Edited built-in presets (name and the gain they now have).
    builtin: Vec<GainPreset>,
    user: Vec<GainPreset>,
    role_gains: Vec<RoleGain>,
    /// Roles whose new tracks start muted.
    role_muted: Vec<AudioRole>,
}

#[derive(Clone, Debug)]
pub struct GainSettings {
    path: Option<PathBuf>,
    stored: Stored,
}

fn invalid(msg: impl Into<String>) -> MediaError {
    MediaError::Invalid(msg.into())
}

fn check_gain(g: f64) -> Result<()> {
    if g.is_finite() && g > 0.0 && g <= MAX_TRACK_GAIN {
        Ok(())
    } else {
        Err(invalid(
            "a preset gain must be above silence and at most +12 dB",
        ))
    }
}

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

impl GainSettings {
    /// `~/.config/vodsmith/gain-presets.json`, or `$VODSMITH_CONFIG_DIR/...`.
    pub fn default_path() -> Option<PathBuf> {
        crate::dirs::config_dir().map(|d| d.join("gain-presets.json"))
    }

    pub fn in_memory() -> GainSettings {
        GainSettings {
            path: None,
            stored: Stored::default(),
        }
    }

    /// A missing file is the defaults: built-in presets, no role defaults.
    pub fn load(path: &Path) -> Result<GainSettings> {
        let stored = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::default(),
            Err(e) => return Err(MediaError::io(path, e)),
        };
        Ok(GainSettings {
            path: Some(path.to_owned()),
            stored,
        })
    }

    pub fn load_default() -> Result<GainSettings> {
        match Self::default_path() {
            Some(p) => Self::load(&p),
            None => Ok(Self::in_memory()),
        }
    }

    /// Loads, or falls back to the defaults (and says so in the log) when the
    /// file is unreadable: a bad settings file must not stop editing.
    pub fn load_or_default() -> GainSettings {
        Self::load_default().unwrap_or_else(|e| {
            tracing::warn!("ignoring unreadable gain-presets.json: {e}");
            Self::in_memory()
        })
    }

    /// The built-in presets (with any edits), then the user's.
    pub fn presets(&self) -> Vec<GainPreset> {
        let mut out = gain::builtin_presets();
        for p in &mut out {
            if let Some(o) = self.stored.builtin.iter().find(|o| same(&o.name, &p.name)) {
                p.gain = o.gain;
            }
        }
        out.extend(self.stored.user.iter().cloned());
        out
    }

    pub fn is_builtin(name: &str) -> bool {
        gain::builtin_presets().iter().any(|p| same(&p.name, name))
    }

    /// The preset called `name` (case does not matter).
    pub fn find(&self, name: &str) -> Option<GainPreset> {
        self.presets().into_iter().find(|p| same(&p.name, name))
    }

    /// Adds a user preset, or changes the gain of the one with this name
    /// (a built-in one is kept as an override). Saves.
    pub fn set_preset(&mut self, name: &str, gain: f64) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(invalid("a preset needs a name"));
        }
        check_gain(gain)?;
        let list = if Self::is_builtin(name) {
            let canonical = gain::builtin_presets()
                .into_iter()
                .find(|p| same(&p.name, name))
                .map(|p| p.name)
                .unwrap_or_else(|| name.to_string());
            self.stored.builtin.retain(|p| !same(&p.name, name));
            self.stored.builtin.push(GainPreset::new(canonical, gain));
            None
        } else {
            Some(&mut self.stored.user)
        };
        if let Some(list) = list {
            match list.iter_mut().find(|p| same(&p.name, name)) {
                Some(p) => p.gain = gain,
                None => list.push(GainPreset::new(name, gain)),
            }
        }
        self.save()
    }

    /// Removes a user preset, or puts an edited built-in one back to its
    /// default. False when there was nothing to do. Saves.
    pub fn remove_preset(&mut self, name: &str) -> Result<bool> {
        let (b, u) = (self.stored.builtin.len(), self.stored.user.len());
        self.stored.builtin.retain(|p| !same(&p.name, name));
        self.stored.user.retain(|p| !same(&p.name, name));
        let changed = (b, u) != (self.stored.builtin.len(), self.stored.user.len());
        if changed {
            self.save()?;
        }
        Ok(changed)
    }

    /// The gain a new track for `role` starts at; `None` when unset.
    pub fn role_gain(&self, role: AudioRole) -> Option<f64> {
        self.stored
            .role_gains
            .iter()
            .find(|r| r.role == role)
            .map(|r| r.gain)
    }

    /// Sets (`Some`) or clears (`None`) the starting gain for `role`. Saves.
    pub fn set_role_gain(&mut self, role: AudioRole, gain: Option<f64>) -> Result<()> {
        if let Some(g) = gain {
            check_gain(g)?;
        }
        self.stored.role_gains.retain(|r| r.role != role);
        if let Some(gain) = gain {
            self.stored.role_gains.push(RoleGain { role, gain });
        }
        self.save()
    }

    /// Whether a new track for `role` starts muted.
    pub fn role_muted(&self, role: AudioRole) -> bool {
        self.stored.role_muted.contains(&role)
    }

    /// Makes new tracks for `role` start muted, or not. Saves.
    pub fn set_role_muted(&mut self, role: AudioRole, muted: bool) -> Result<()> {
        self.stored.role_muted.retain(|r| *r != role);
        if muted {
            self.stored.role_muted.push(role);
        }
        self.save()
    }

    /// The built-in role defaults: Music -45 %, Mic +1 dB.
    pub fn set_kdenlive_role_defaults(&mut self) -> Result<()> {
        self.set_role_gain(AudioRole::Music, Some(gain::LOWER_MUSIC_GAIN))?;
        self.set_role_gain(
            AudioRole::Mic,
            Some(gain::db_to_linear(gain::VOICE_BOOST_DB)),
        )
    }

    fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        crate::library::write_atomic(path, &serde_json::to_vec_pretty(&self.stored)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("gain-presets.json");
        (d, p)
    }

    #[test]
    fn defaults_are_the_two_builtin_presets_and_no_role_gains() {
        let (_d, p) = file();
        let s = GainSettings::load(&p).unwrap();
        let names: Vec<_> = s.presets().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["Lower music", "Voice boost"]);
        assert_eq!(s.find("lower MUSIC").unwrap().gain, 0.55);
        assert_eq!(s.role_gain(AudioRole::Music), None);
        assert!(!s.role_muted(AudioRole::Other));
        assert!(!p.exists(), "loading writes nothing");
    }

    #[test]
    fn a_role_can_start_muted_and_it_is_saved() {
        let (_d, p) = file();
        let mut s = GainSettings::load(&p).unwrap();
        s.set_role_muted(AudioRole::Other, true).unwrap();
        s.set_role_muted(AudioRole::Other, true).unwrap();
        let again = GainSettings::load(&p).unwrap();
        assert!(again.role_muted(AudioRole::Other));
        assert!(!again.role_muted(AudioRole::Mic));
        s.set_role_muted(AudioRole::Other, false).unwrap();
        assert!(!GainSettings::load(&p).unwrap().role_muted(AudioRole::Other));
    }

    #[test]
    fn presets_persist_and_builtins_can_be_edited_and_reset() {
        let (_d, p) = file();
        let mut s = GainSettings::load(&p).unwrap();
        s.set_preset("Quiet", 0.25).unwrap();
        s.set_preset("lower music", 0.6).unwrap();
        s.set_preset("Quiet", 0.3).unwrap();
        let s = GainSettings::load(&p).unwrap();
        let all = s.presets();
        assert_eq!(all.len(), 3, "{all:?}");
        assert_eq!(all[0], GainPreset::new("Lower music", 0.6));
        assert_eq!(s.find("quiet").unwrap().gain, 0.3);
        let mut s = s;
        assert!(s.remove_preset("Quiet").unwrap());
        assert!(s.remove_preset("Lower music").unwrap(), "reset");
        assert!(!s.remove_preset("Lower music").unwrap());
        let s = GainSettings::load(&p).unwrap();
        assert_eq!(s.presets(), gain::builtin_presets());
    }

    #[test]
    fn bad_presets_are_refused_and_nothing_is_written() {
        let (_d, p) = file();
        let mut s = GainSettings::load(&p).unwrap();
        assert!(s.set_preset("  ", 0.5).is_err());
        assert!(s.set_preset("x", 0.0).is_err());
        assert!(s.set_preset("x", 4.5).is_err());
        assert!(s.set_preset("x", f64::NAN).is_err());
        assert!(s.set_role_gain(AudioRole::Mic, Some(9.0)).is_err());
        assert!(!p.exists());
    }

    #[test]
    fn role_defaults_persist_and_clear() {
        let (_d, p) = file();
        let mut s = GainSettings::load(&p).unwrap();
        s.set_kdenlive_role_defaults().unwrap();
        let mut s = GainSettings::load(&p).unwrap();
        assert_eq!(s.role_gain(AudioRole::Music), Some(0.55));
        let mic = s.role_gain(AudioRole::Mic).unwrap();
        assert!((20.0 * mic.log10() - 1.0).abs() < 1e-9);
        assert_eq!(s.role_gain(AudioRole::Game), None);
        s.set_role_gain(AudioRole::Music, None).unwrap();
        assert_eq!(
            GainSettings::load(&p).unwrap().role_gain(AudioRole::Music),
            None
        );
    }
}
