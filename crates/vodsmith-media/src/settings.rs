//! Per-project analysis settings, stored in `.vodsmith/analysis.json`
//! beside the cache and never in the project file.
//!
//! The settings turn into the parameter structs of the analyses. Each of
//! those hashes its parameters into the cache key, so changing a value makes
//! the next run compute a new artifact instead of overwriting the old one
//! (switching back reuses the earlier result).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::time::Ns;

use crate::activity::ActivityParams;
use crate::dead_air::{CacheSources, DeadAirParams, DeadAirWeights};
use crate::error::{MediaError, Result};
use crate::models;
use crate::silence::SilenceParams;

/// Silence detection levels for one stream (dBFS, seconds).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SilenceSettings {
    pub enter_db: f32,
    pub leave_db: f32,
    pub min_silence_secs: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalysisSettings {
    pub mic: SilenceSettings,
    pub game: SilenceSettings,
    /// Frame difference below this is "low visual activity".
    pub activity_low_diff: f32,
    pub activity_low_min_secs: f64,
    /// Score a moment needs to count as dead air (0 to 1).
    pub threshold: f32,
    /// Shortest dead-air stretch, seconds.
    pub min_cut_secs: f64,
    /// No talking at least this long is a cut too, whatever the game does;
    /// 0 turns it off. Seconds.
    pub long_quiet_secs: f64,
    /// What dead air is judged on: the voice only (the default:
    /// a pause in the narration is dead air whatever the game does), or
    /// every signal with [`weights`](Self::weights).
    pub dead_air_from: DeadAirFrom,
    pub weights: DeadAirWeights,
    /// whisper model name (see `models::MODELS`).
    pub whisper_model: String,
    /// How much silence stays before the first
    /// word, seconds.
    pub trim_lead_in_secs: f64,
    /// ... and after the last word, seconds.
    pub trim_tail_out_secs: f64,
    /// Sound shorter than this is not speech when the bounds come from
    /// silence ranges (a cough, a mic bump), seconds.
    pub min_speech_secs: f64,
    /// The rough cut also puts the game's voice-over first: it transcribes
    /// the Game streams, boosts the Game track over every line and ducks the
    /// Mic track under it.
    pub rough_voice_over: bool,
}

/// See [`AnalysisSettings::dead_air_from`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadAirFrom {
    /// The mic is silent and nothing is transcribed.
    #[default]
    Voice,
    /// The mic, the game audio, the picture, loading screens, game events
    /// and the transcript, weighted.
    Everything,
}

impl SilenceSettings {
    fn from_params(p: SilenceParams) -> Self {
        SilenceSettings {
            enter_db: p.enter_db,
            leave_db: p.leave_db,
            min_silence_secs: p.min_silence.as_secs_f64(),
        }
    }

    fn params(&self) -> SilenceParams {
        SilenceParams {
            enter_db: self.enter_db,
            leave_db: self.leave_db,
            min_silence: Ns::from_secs_f64(self.min_silence_secs),
            ..SilenceParams::mic()
        }
    }
}

impl Default for SilenceSettings {
    fn default() -> Self {
        Self::from_params(SilenceParams::mic())
    }
}

impl Default for AnalysisSettings {
    fn default() -> Self {
        let a = ActivityParams::default();
        let d = DeadAirParams::default();
        AnalysisSettings {
            mic: SilenceSettings::from_params(SilenceParams::mic()),
            game: SilenceSettings::from_params(SilenceParams::game()),
            activity_low_diff: a.low_diff,
            activity_low_min_secs: a.low_min.as_secs_f64(),
            threshold: d.threshold,
            min_cut_secs: d.min_cut.as_secs_f64(),
            long_quiet_secs: d.long_quiet.as_secs_f64(),
            dead_air_from: DeadAirFrom::default(),
            weights: d.weights,
            whisper_model: models::DEFAULT_MODEL.to_string(),
            trim_lead_in_secs: 0.5,
            trim_tail_out_secs: 1.0,
            min_speech_secs: 0.4,
            rough_voice_over: false,
        }
    }
}

fn invalid(msg: impl Into<String>) -> MediaError {
    MediaError::Invalid(msg.into())
}

impl AnalysisSettings {
    /// `<project>/.vodsmith/analysis.json`
    pub fn path(paths: &ProjectPaths) -> PathBuf {
        paths.state_dir().join("analysis.json")
    }

    /// Loads the project's settings; a missing file means the defaults.
    pub fn load(paths: &ProjectPaths) -> Result<AnalysisSettings> {
        let path = Self::path(paths);
        match std::fs::read(&path) {
            Ok(b) => {
                let s: AnalysisSettings = serde_json::from_slice(&b)?;
                s.validate()?;
                Ok(s)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(MediaError::io(&path, e)),
        }
    }

    /// Saves atomically (temp file, fsync, rename).
    pub fn save(&self, paths: &ProjectPaths) -> Result<()> {
        self.validate()?;
        crate::library::write_atomic(&Self::path(paths), &serde_json::to_vec_pretty(self)?)
    }

    pub fn validate(&self) -> Result<()> {
        let db_ok = |v: f32| v.is_finite() && (-100.0..=0.0).contains(&v);
        for (name, s) in [("mic", &self.mic), ("game", &self.game)] {
            if !db_ok(s.enter_db) || !db_ok(s.leave_db) {
                return Err(invalid(format!("{name} levels must be -100 to 0 dBFS")));
            }
            if s.leave_db < s.enter_db {
                return Err(invalid(format!(
                    "{name}: the end level must not be below the start level"
                )));
            }
            if !s.min_silence_secs.is_finite() || s.min_silence_secs <= 0.0 {
                return Err(invalid(format!("{name}: minimum silence must be above 0")));
            }
        }
        if !self.activity_low_diff.is_finite() || !(0.0..=1.0).contains(&self.activity_low_diff) {
            return Err(invalid("visual activity threshold must be between 0 and 1"));
        }
        if !self.activity_low_min_secs.is_finite() || self.activity_low_min_secs <= 0.0 {
            return Err(invalid("minimum low-activity time must be above 0"));
        }
        if !self.threshold.is_finite() || !(0.0..=1.0).contains(&self.threshold) {
            return Err(invalid("threshold must be between 0 and 1"));
        }
        if !self.min_cut_secs.is_finite() || self.min_cut_secs <= 0.0 {
            return Err(invalid("minimum cut length must be above 0"));
        }
        if !self.long_quiet_secs.is_finite()
            || !(self.long_quiet_secs == 0.0 || (10.0..=3600.0).contains(&self.long_quiet_secs))
        {
            return Err(invalid(
                "no-talking cuts must be 0 (off) or 10 to 3600 seconds",
            ));
        }
        let w = &self.weights;
        let ws = [
            w.mic_silent,
            w.game_quiet,
            w.visual_low,
            w.loading,
            w.no_events,
            w.no_speech,
        ];
        if ws.iter().any(|v| !v.is_finite() || *v < 0.0) || ws.iter().sum::<f32>() <= 0.0 {
            return Err(invalid(
                "weights must not be negative and must not all be zero",
            ));
        }
        for (name, v) in [
            ("lead-in", self.trim_lead_in_secs),
            ("tail-out", self.trim_tail_out_secs),
        ] {
            if !v.is_finite() || !(0.0..=60.0).contains(&v) {
                return Err(invalid(format!(
                    "trim {name} must be between 0 and 60 seconds"
                )));
            }
        }
        if !self.min_speech_secs.is_finite() || self.min_speech_secs <= 0.0 {
            return Err(invalid("minimum speech length must be above 0"));
        }
        if models::spec(&self.whisper_model).is_none() {
            return Err(invalid(format!(
                "unknown whisper model '{}'",
                self.whisper_model
            )));
        }
        Ok(())
    }

    pub fn mic_params(&self) -> SilenceParams {
        self.mic.params()
    }

    pub fn game_params(&self) -> SilenceParams {
        self.game.params()
    }

    pub fn activity_params(&self) -> ActivityParams {
        ActivityParams {
            low_diff: self.activity_low_diff,
            low_min: Ns::from_secs_f64(self.activity_low_min_secs),
            ..ActivityParams::default()
        }
    }

    pub fn dead_air_params(&self) -> DeadAirParams {
        let base = DeadAirParams {
            weights: self.weights,
            threshold: self.threshold,
            min_cut: Ns::from_secs_f64(self.min_cut_secs),
            long_quiet: Ns::from_secs_f64(self.long_quiet_secs),
            ..DeadAirParams::default()
        };
        match self.dead_air_from {
            DeadAirFrom::Everything => base,
            // Only the voice: the mic and the transcript, either alone is
            // enough (a recording not transcribed yet still gets cuts).
            DeadAirFrom::Voice => DeadAirParams {
                weights: DeadAirWeights {
                    mic_silent: 0.5,
                    game_quiet: 0.0,
                    visual_low: 0.0,
                    loading: 0.0,
                    no_events: 0.0,
                    no_speech: 0.5,
                },
                min_signals: 1,
                ..base
            },
        }
    }

    /// Cache sources for one recording's streams under these settings.
    pub fn sources(
        &self,
        mic_stream: Option<u32>,
        game_stream: Option<u32>,
        has_video: bool,
    ) -> CacheSources {
        CacheSources {
            mic: self.mic_params(),
            game: self.game_params(),
            activity: self.activity_params(),
            ..CacheSources::new(mic_stream, game_stream, has_video)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::dead_air::{DeadAirInputs, score_candidates};
    use vodsmith_core::time::Range;

    #[test]
    fn voice_only_dead_air_cuts_a_pause_in_a_busy_fight() {
        let r = |a: f64, b: f64| Range::new(Ns::from_secs_f64(a), Ns::from_secs_f64(b));
        let inputs = DeadAirInputs {
            duration: Ns::from_secs_f64(60.0),
            mic_silent: Some(vec![r(20.0, 35.0)]),
            // The game is loud and the picture busy the whole time.
            game_quiet: Some(vec![]),
            visual_low: Some(vec![]),
            loading: Some(vec![]),
            events: None,
            speech: Some(vec![r(0.0, 19.0), r(36.0, 60.0)]),
        };
        let voice = AnalysisSettings::default();
        assert_eq!(voice.dead_air_from, DeadAirFrom::Voice);
        let c = score_candidates(&inputs, &voice.dead_air_params());
        assert_eq!(c.len(), 1, "{c:?}");
        let everything = AnalysisSettings {
            dead_air_from: DeadAirFrom::Everything,
            ..AnalysisSettings::default()
        };
        assert!(score_candidates(&inputs, &everything.dead_air_params()).is_empty());
    }

    use super::*;

    #[test]
    fn defaults_match_the_analysis_defaults() {
        let s = AnalysisSettings::default();
        assert_eq!(s.mic_params(), SilenceParams::mic());
        assert_eq!(s.game_params(), SilenceParams::game());
        assert_eq!(s.activity_params(), ActivityParams::default());
        // Everything is the weighted scorer's own defaults.
        let all = AnalysisSettings {
            dead_air_from: DeadAirFrom::Everything,
            ..s.clone()
        };
        assert_eq!(all.dead_air_params(), DeadAirParams::default());
        assert_eq!(s.whisper_model, "medium.en");
        s.validate().unwrap();
    }

    #[test]
    fn changed_values_change_the_cache_hashes() {
        let a = AnalysisSettings::default();
        let mut b = a.clone();
        b.mic.enter_db = -50.0;
        b.min_cut_secs = 4.0;
        b.activity_low_diff = 0.01;
        assert_ne!(a.mic_params().hash(0), b.mic_params().hash(0));
        assert_eq!(a.game_params().hash(1), b.game_params().hash(1));
        assert_ne!(a.activity_params().hash(), b.activity_params().hash());
        assert_ne!(a.dead_air_params().hash(), b.dead_air_params().hash());
    }

    #[test]
    fn save_load_round_trip_and_partial_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(dir.path());
        assert_eq!(
            AnalysisSettings::load(&paths).unwrap(),
            AnalysisSettings::default()
        );
        let s = AnalysisSettings {
            min_cut_secs: 3.0,
            whisper_model: "small.en".into(),
            ..AnalysisSettings::default()
        };
        s.save(&paths).unwrap();
        assert_eq!(AnalysisSettings::load(&paths).unwrap(), s);
        assert!(crate::library::no_temp_files(
            AnalysisSettings::path(&paths).parent().unwrap()
        ));

        std::fs::write(AnalysisSettings::path(&paths), br#"{"threshold": 0.6}"#).unwrap();
        let p = AnalysisSettings::load(&paths).unwrap();
        assert_eq!(p.threshold, 0.6);
        assert_eq!(p.min_cut_secs, 8.0);
    }

    #[test]
    fn min_cut_changes_candidates_and_new_params_are_new_cache_entries() {
        use crate::cache::{Artifact, ArtifactKind, CacheDb};
        use crate::dead_air::{candidates, load_inputs};
        use crate::silence::SilenceResult;
        use vodsmith_core::time::Range;

        let sec = |v: f64| Ns::from_secs_f64(v);
        let db = CacheDb::open_in_memory().unwrap();
        let base = AnalysisSettings::default();
        let sil = SilenceResult {
            window: Ns(50_000_000),
            ranges: vec![
                Range::new(sec(10.0), sec(14.0)),
                Range::new(sec(20.0), sec(40.0)),
            ],
            rms_db: vec![],
        };
        db.put_artifact(&Artifact::ready(
            "k",
            ArtifactKind::Silence,
            &base.mic_params().hash(0),
            None,
            Some(sil.encode()),
        ))
        .unwrap();
        let events: Vec<crate::logevents::MappedEvent> = vec![];
        let count = |s: &AnalysisSettings| {
            let src = s.sources(Some(0), None, false);
            let i = load_inputs(&db, "k", sec(60.0), &src, Some(&events), None).unwrap();
            (
                i.present(),
                candidates(&db, "k", &i, &s.dead_air_params())
                    .unwrap()
                    .len(),
            )
        };
        assert_eq!(count(&base), (2, 1));
        let short = AnalysisSettings {
            min_cut_secs: 3.0,
            ..base.clone()
        };
        assert_eq!(count(&short), (2, 2));
        // Other mic levels hash differently: the cached result is not reused.
        let mut other = base;
        other.mic.enter_db = -50.0;
        assert_eq!(count(&other), (1, 0));
    }

    #[test]
    fn invalid_values_are_rejected() {
        let ok = AnalysisSettings::default();
        let mut s = ok.clone();
        s.threshold = 1.5;
        assert!(s.validate().is_err());
        let mut s = ok.clone();
        s.min_cut_secs = 0.0;
        assert!(s.validate().is_err());
        let mut s = ok.clone();
        s.mic.leave_db = -60.0;
        assert!(s.validate().is_err());
        let mut s = ok.clone();
        s.whisper_model = "nope".into();
        assert!(s.validate().is_err());
        let mut s = ok;
        s.weights = DeadAirWeights {
            mic_silent: 0.0,
            game_quiet: 0.0,
            visual_low: 0.0,
            loading: 0.0,
            no_events: 0.0,
            no_speech: 0.0,
        };
        assert!(s.validate().is_err());
    }
}
