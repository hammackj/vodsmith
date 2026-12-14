//! dB / linear-gain helpers shared by the track headers and the clip
//! audio inspector.

use vodsmith_core::edit::MAX_TRACK_GAIN;

/// Gain at or below this many dB is silence (shown as "-inf").
pub const MIN_DB: f64 = -60.0;
pub const MAX_DB: f64 = 12.0;

/// Linear gain to dB, silence as [`MIN_DB`].
pub fn gain_to_db(gain: f64) -> f64 {
    if gain <= 0.0 {
        MIN_DB
    } else {
        (20.0 * gain.log10()).clamp(MIN_DB, MAX_DB)
    }
}

/// dB to linear gain. Within 0.05 dB of unity gives exactly 1.0; the top of
/// the range is capped at the core's maximum.
pub fn db_to_gain(db: f64) -> f64 {
    if db <= MIN_DB {
        0.0
    } else if db.abs() < 0.05 {
        1.0
    } else {
        10f64.powf(db / 20.0).min(MAX_TRACK_GAIN)
    }
}

pub fn format_db(db: f64) -> String {
    if db <= MIN_DB {
        "-inf".into()
    } else {
        format!("{db:.1}")
    }
}

pub fn parse_db(s: &str) -> Option<f64> {
    let t = s.trim().trim_end_matches("dB").trim();
    if t.eq_ignore_ascii_case("-inf") {
        return Some(MIN_DB);
    }
    t.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_conversions() {
        assert_eq!(db_to_gain(0.0), 1.0);
        assert_eq!(db_to_gain(0.04), 1.0);
        assert_eq!(db_to_gain(MIN_DB), 0.0);
        assert_eq!(db_to_gain(-100.0), 0.0);
        assert!((db_to_gain(-6.0) - 0.501_187).abs() < 1e-5);
        assert!(db_to_gain(MAX_DB) <= MAX_TRACK_GAIN);
        assert_eq!(gain_to_db(0.0), MIN_DB);
        assert!(gain_to_db(1.0).abs() < 1e-9);
        assert!((gain_to_db(2.0) - 6.0206).abs() < 1e-3);
        // Round trip for typical values.
        for db in [-30.0, -12.0, -3.5, 3.0, 9.0] {
            assert!((gain_to_db(db_to_gain(db)) - db).abs() < 1e-9);
        }
    }

    #[test]
    fn db_text() {
        assert_eq!(format_db(MIN_DB), "-inf");
        assert_eq!(format_db(-3.04), "-3.0");
        assert_eq!(parse_db("-inf"), Some(MIN_DB));
        assert_eq!(parse_db(" -6.5 dB"), Some(-6.5));
        assert_eq!(parse_db("abc"), None);
    }
}
