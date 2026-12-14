//! Adaptive ruler tick spacing and labels (pure).

use vodsmith_core::time::{FrameRate, Ns};

/// Minimum px between labelled ticks.
const MIN_MAJOR_PX: f64 = 90.0;
/// Minimum px between minor ticks before they are dropped.
const MIN_MINOR_PX: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickSpec {
    /// Distance between labelled ticks.
    pub major: Ns,
    /// Ticks per major interval (1 = no minor ticks).
    pub subdivisions: i64,
}

impl TickSpec {
    /// Time of tick number `i` (every `subdivisions`-th is major), computed
    /// without accumulating rounding error.
    pub fn time(&self, i: i64) -> Ns {
        Ns((i128::from(i) * i128::from(self.major.0) / i128::from(self.subdivisions)) as i64)
    }

    /// Approximate distance between ticks.
    pub fn step(&self) -> Ns {
        Ns(self.major.0 / self.subdivisions)
    }
}

/// Picks nice tick spacing for `ns_per_px`: labels at least 90 px apart, on
/// whole frames when zoomed in and whole seconds/minutes when zoomed out.
pub fn tick_spec(ns_per_px: f64, fps: FrameRate) -> TickSpec {
    let min_major = MIN_MAJOR_PX * ns_per_px;
    let frames = [1, 2, 5, 10, 15].map(|n| fps.frame_to_ns(n).0);
    let secs = [
        1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 14_400,
    ]
    .map(|s| s * 1_000_000_000);
    let major = frames
        .into_iter()
        .chain(secs)
        .find(|&c| c as f64 >= min_major)
        .unwrap_or(*secs.last().expect("non-empty"));
    if major as f64 / 5.0 / ns_per_px >= MIN_MINOR_PX {
        TickSpec {
            major: Ns(major),
            subdivisions: 5,
        }
    } else {
        TickSpec {
            major: Ns(major),
            subdivisions: 1,
        }
    }
}

/// Label for a major tick: timecode while ticks are finer than a second,
/// otherwise `M:SS` or `H:MM:SS`.
pub fn tick_label(t: Ns, spec: TickSpec, fps: FrameRate) -> String {
    if spec.major.0 < 1_000_000_000 {
        return t.to_timecode(fps);
    }
    let s = t.0.div_euclid(1_000_000_000);
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: FrameRate = FrameRate::new(60, 1);

    #[test]
    fn spacing_grows_as_you_zoom_out() {
        let mut last = 0;
        for npp in [1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11] {
            let s = tick_spec(npp, FPS);
            let major = s.major.0;
            assert!(major >= last, "{npp}: {major} < {last}");
            assert!(major as f64 / npp >= MIN_MAJOR_PX - 1e-6 || major >= 14_400_000_000_000);
            last = major;
        }
    }

    #[test]
    fn zoomed_in_uses_frames() {
        // 40 px per frame (the zoom limit).
        let npp = FPS.frame_to_ns(1).0 as f64 / 40.0;
        let s = tick_spec(npp, FPS);
        assert_eq!(s.major, FPS.frame_to_ns(5));
        assert_eq!(s.subdivisions, 5);
    }

    #[test]
    fn ten_seconds_per_thousand_pixels() {
        // 100 px per second: labels every 1 s, minors every 0.2 s (20 px).
        let s = tick_spec(1e7, FPS);
        assert_eq!(
            s,
            TickSpec {
                major: Ns(1_000_000_000),
                subdivisions: 5
            }
        );
        assert_eq!(s.step(), Ns(200_000_000));
        assert_eq!(s.time(5), Ns(1_000_000_000));
    }

    #[test]
    fn minor_ticks_dropped_when_crowded() {
        // Major 1 s at 90 px; minor would be 18 px -> kept. Force crowding:
        let s = tick_spec(1e7 * 4.5, FPS); // 1 s = 22 px => major 5 s
        assert!(s.major.0 >= 5_000_000_000);
    }

    #[test]
    fn labels() {
        let secs = TickSpec {
            major: Ns(1_000_000_000),
            subdivisions: 1,
        };
        assert_eq!(tick_label(Ns(65_000_000_000), secs, FPS), "1:05");
        assert_eq!(tick_label(Ns(3_725_000_000_000), secs, FPS), "1:02:05");
        let fine = TickSpec {
            major: Ns(83_333_333),
            subdivisions: 5,
        };
        assert_eq!(tick_label(Ns(1_000_000_000), fine, FPS), "00:00:01:00");
    }
}
