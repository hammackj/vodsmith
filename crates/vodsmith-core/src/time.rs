//! Frame-accurate time math. This is the only module that converts between
//! nanoseconds and frames (decision Q9).
//!
//! Time is stored as integer nanoseconds ([`Ns`]). Floats appear only when
//! parsing user input ([`Ns::from_secs_f64`]) and never on the storage path.
//! Timecodes are non-drop-frame: `HH:MM:SS:FF` counts frames using the
//! nominal (rounded) frame rate, so 29.97 fps labels frames 0..=29 per second
//! and the label drifts from wall-clock time. That is fine for an editor
//! whose cuts are frame numbers, not broadcast timecode.

use std::fmt;
use std::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use serde::{Deserialize, Serialize};

/// Wall-clock seconds since the Unix epoch (0 for a clock set before 1970):
/// the one place the crates above read "now" for stored timestamps.
pub fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// [`unix_secs`] as `i64`, for timestamps stored signed (token expiry,
/// quota days).
pub fn unix_secs_i64() -> i64 {
    i64::try_from(unix_secs()).unwrap_or(i64::MAX)
}

const NS_PER_SEC: i128 = 1_000_000_000;

/// The largest time (in either direction) that user input and edit commands
/// may carry: 1000 hours. Far beyond any real project, far below `i64::MAX`
/// so frame math never comes near overflow.
pub const MAX_TIME: Ns = Ns(1000 * 3600 * 1_000_000_000);

/// A point in time or a duration, in integer nanoseconds.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Ns(pub i64);

impl Ns {
    pub const ZERO: Ns = Ns(0);

    /// True if the time is within +/- [`MAX_TIME`].
    pub fn is_sane(self) -> bool {
        self.0.unsigned_abs() <= MAX_TIME.0 as u64
    }

    /// Converts seconds from user input. Never use for stored values.
    pub fn from_secs_f64(secs: f64) -> Ns {
        Ns((secs * 1e9).round() as i64)
    }

    /// Seconds as a float, for display and non-storage math only.
    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / 1e9
    }

    /// `H:MM:SS.mmm` (milliseconds truncated toward zero). Negative values
    /// get a leading `-`.
    pub fn to_clock(self) -> String {
        self.to_clock_inner()
    }

    /// Like [`to_clock`](Self::to_clock), but a value that is not a whole
    /// millisecond (which the clock would truncate, even to `-0:00:00.000`)
    /// is shown in raw nanoseconds instead.
    pub fn to_clock_exact(self) -> String {
        if self.0 % 1_000_000 == 0 {
            self.to_clock_inner()
        } else {
            format!("{} ns", self.0)
        }
    }

    fn to_clock_inner(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let total_ms = self.0.unsigned_abs() / 1_000_000;
        let ms = total_ms % 1000;
        let total_s = total_ms / 1000;
        format!(
            "{sign}{}:{:02}:{:02}.{ms:03}",
            total_s / 3600,
            (total_s / 60) % 60,
            total_s % 60
        )
    }

    /// `HH:MM:SS:FF` non-drop-frame timecode at `rate` (frame is floored).
    pub fn to_timecode(self, rate: FrameRate) -> String {
        let frame = rate.ns_to_frame_floor(self);
        let sign = if frame < 0 { "-" } else { "" };
        let frame = frame.unsigned_abs();
        let fps = u64::from(rate.nominal_fps());
        let total_s = frame / fps;
        format!(
            "{sign}{:02}:{:02}:{:02}:{:02}",
            total_s / 3600,
            (total_s / 60) % 60,
            total_s % 60,
            frame % fps
        )
    }
}

impl Add for Ns {
    type Output = Ns;
    fn add(self, rhs: Ns) -> Ns {
        Ns(self.0.saturating_add(rhs.0))
    }
}
impl Sub for Ns {
    type Output = Ns;
    fn sub(self, rhs: Ns) -> Ns {
        Ns(self.0.saturating_sub(rhs.0))
    }
}
impl Neg for Ns {
    type Output = Ns;
    fn neg(self) -> Ns {
        Ns(self.0.saturating_neg())
    }
}
impl AddAssign for Ns {
    fn add_assign(&mut self, rhs: Ns) {
        self.0 = self.0.saturating_add(rhs.0);
    }
}
impl SubAssign for Ns {
    fn sub_assign(&mut self, rhs: Ns) {
        self.0 = self.0.saturating_sub(rhs.0);
    }
}

/// A constant clip speed as a rational: `num/den`
/// source seconds play per timeline second, so 4/1 is 4x faster and 1/2 is
/// half speed. Always reduced, both parts positive, within
/// [`Speed::MIN`]..=[`Speed::MAX`] when built through [`Speed::new`]. The
/// default is 1/1 (normal speed).
///
/// This is the only place that scales a length between source time and
/// timeline time; clip positions go through `Clip::source_to_timeline` and
/// `Clip::timeline_to_source`, which use it. All math is exact i128 integer
/// math, ties away from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Speed {
    pub num: i64,
    pub den: i64,
}

impl Default for Speed {
    fn default() -> Speed {
        Speed::NORMAL
    }
}

impl Speed {
    pub const NORMAL: Speed = Speed { num: 1, den: 1 };
    /// The slowest allowed speed, 0.25x.
    pub const MIN: Speed = Speed { num: 1, den: 4 };
    /// The fastest allowed speed, 16x.
    pub const MAX: Speed = Speed { num: 16, den: 1 };

    /// `num/den` reduced; `None` if either is not positive or the speed is
    /// outside 0.25x..=16x.
    pub fn new(num: i64, den: i64) -> Option<Speed> {
        if num <= 0 || den <= 0 {
            return None;
        }
        fn gcd(a: i64, b: i64) -> i64 {
            if b == 0 { a } else { gcd(b, a % b) }
        }
        let g = gcd(num, den);
        let s = Speed {
            num: num / g,
            den: den / g,
        };
        let (lo, hi) = (Speed::MIN, Speed::MAX);
        let ok = i128::from(s.num) * i128::from(lo.den) >= i128::from(lo.num) * i128::from(s.den)
            && i128::from(s.num) * i128::from(hi.den) <= i128::from(hi.num) * i128::from(s.den);
        ok.then_some(s)
    }

    /// A whole-number speed such as 2x.
    pub fn times(n: i64) -> Option<Speed> {
        Speed::new(n, 1)
    }

    /// A user-typed speed (`2.5`, `0.5`): rounded to 1/1000 and reduced.
    pub fn from_f64(x: f64) -> Option<Speed> {
        if !x.is_finite() {
            return None;
        }
        Speed::new((x * 1000.0).round() as i64, 1000)
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    pub fn is_normal(&self) -> bool {
        *self == Speed::NORMAL
    }

    /// True if the stored parts form a legal speed (data from a file).
    pub fn is_valid(self) -> bool {
        Speed::new(self.num, self.den) == Some(self)
    }

    /// `x * num / den`, rounded to nearest, ties away from zero.
    fn scale(x: i64, mul: i64, div: i64) -> i64 {
        let n = i128::from(x) * i128::from(mul);
        let d = i128::from(div);
        let q = (n.abs() * 2 + d) / (2 * d);
        let q = if n < 0 { -q } else { q };
        q.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    /// `x * num / den`, rounded down.
    fn scale_floor(x: i64, mul: i64, div: i64) -> i64 {
        (i128::from(x) * i128::from(mul))
            .div_euclid(i128::from(div))
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    /// How long `src` of source plays on the timeline: `src / speed`.
    pub fn to_timeline(self, src: Ns) -> Ns {
        Ns(Speed::scale(src.0, self.den, self.num))
    }

    /// How much source `tl` of timeline consumes: `tl * speed`.
    pub fn to_source(self, tl: Ns) -> Ns {
        Ns(Speed::scale(tl.0, self.num, self.den))
    }

    /// [`to_source`](Self::to_source) rounded down: the source a timeline
    /// length is guaranteed to fit within.
    pub fn to_source_floor(self, tl: Ns) -> Ns {
        Ns(Speed::scale_floor(tl.0, self.num, self.den))
    }

    /// [`to_timeline`](Self::to_timeline) rounded down: the timeline length
    /// that a source length is guaranteed to cover.
    pub fn to_timeline_floor(self, src: Ns) -> Ns {
        Ns(Speed::scale_floor(src.0, self.den, self.num))
    }

    /// The same in whole frames: `n` timeline frames consume this many
    /// source frames (the source is read on the project's frame grid).
    pub fn frames_to_source(self, n: i64) -> i64 {
        Speed::scale(n, self.num, self.den)
    }

    /// `n` source frames play for this many timeline frames.
    pub fn frames_to_timeline(self, n: i64) -> i64 {
        Speed::scale(n, self.den, self.num)
    }

    /// Source frames to timeline frames, rounded down.
    pub fn frames_to_timeline_floor(self, n: i64) -> i64 {
        Speed::scale_floor(n, self.den, self.num)
    }

    /// A speed as typed: `4`, `4x`, `4×`, `0.5x`, `1/2`, or `normal`.
    pub fn parse(text: &str) -> Result<Speed, String> {
        let t = text.trim().to_lowercase();
        let t = t.trim_end_matches(['x', '×']).trim();
        if t == "normal" || t == "1" {
            return Ok(Speed::NORMAL);
        }
        let range = "a speed is between 0.25x and 16x";
        if let Some((n, d)) = t.split_once('/') {
            let (n, d) = (n.trim().parse::<i64>(), d.trim().parse::<i64>());
            return match (n, d) {
                (Ok(n), Ok(d)) => Speed::new(n, d).ok_or_else(|| range.to_string()),
                _ => Err(format!("{text:?} is not a speed (try 4x, 0.5x or 1/2)")),
            };
        }
        match t.parse::<f64>() {
            Ok(x) => Speed::from_f64(x).ok_or_else(|| range.to_string()),
            Err(_) => Err(format!("{text:?} is not a speed (try 4x, 0.5x or 1/2)")),
        }
    }

    /// "4x", "0.5x", "1.25x".
    pub fn label(self) -> String {
        let f = self.as_f64();
        if (f - f.round()).abs() < 1e-9 {
            format!("{}x", f.round() as i64)
        } else {
            let s = format!("{f:.3}");
            format!("{}x", s.trim_end_matches('0').trim_end_matches('.'))
        }
    }
}

/// A rational frame rate, e.g. `60/1` or `60000/1001`. Both fields must be
/// non-zero; [`FrameRate::is_valid`] checks data that came from a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameRate {
    pub num: u32,
    pub den: u32,
}

impl FrameRate {
    pub const fn new(num: u32, den: u32) -> FrameRate {
        FrameRate { num, den }
    }

    pub fn is_valid(self) -> bool {
        self.num > 0 && self.den > 0
    }

    /// The start of frame `n`: `round(n * 1e9 * den / num)`, ties away from
    /// zero, in exact i128 integer math.
    pub fn frame_to_ns(self, n: i64) -> Ns {
        let num = i128::from(n) * NS_PER_SEC * i128::from(self.den);
        let d = i128::from(self.num);
        let q = (num.abs() * 2 + d) / (2 * d);
        let q = if num < 0 { -q } else { q };
        // Saturate rather than wrap for frame numbers beyond the i64 range.
        Ns(q.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
    }

    /// The frame whose start is at or before `t`.
    ///
    /// Defined against [`frame_to_ns`](Self::frame_to_ns) rather than the
    /// exact rational, because `frame_to_ns` rounds: frame 1 at 60000/1001 is
    /// 16_683_333 ns, slightly before the exact 16_683_333.33, and must still
    /// map back to frame 1.
    pub fn ns_to_frame_floor(self, t: Ns) -> i64 {
        let exact = (i128::from(t.0) * i128::from(self.num))
            .div_euclid(NS_PER_SEC * i128::from(self.den))
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        // The exact floor can be off by one in either direction after rounding.
        if self.frame_to_ns(exact.saturating_add(1)) <= t {
            exact.saturating_add(1)
        } else if self.frame_to_ns(exact) > t {
            exact.saturating_sub(1)
        } else {
            exact
        }
    }

    /// The frame whose start is nearest to `t` (ties go to the later frame).
    pub fn ns_to_frame_round(self, t: Ns) -> i64 {
        let f = self.ns_to_frame_floor(t);
        let before = t - self.frame_to_ns(f);
        let after = self.frame_to_ns(f.saturating_add(1)) - t;
        if before < after {
            f
        } else {
            f.saturating_add(1)
        }
    }

    /// Snaps `t` to the nearest frame boundary. Idempotent.
    pub fn snap(self, t: Ns) -> Ns {
        self.frame_to_ns(self.ns_to_frame_round(t))
    }

    /// True if `t` is exactly on a frame boundary.
    pub fn is_aligned(self, t: Ns) -> bool {
        self.snap(t) == t
    }

    /// Duration of one frame, rounded to whole nanoseconds. For display and
    /// tolerances only; use [`frame_to_ns`](Self::frame_to_ns) for positions.
    pub fn frame_duration_approx(self) -> Ns {
        self.frame_to_ns(1)
    }

    /// This rate with `num` and `den` divided by their gcd (`480/2` is `240/1`).
    pub fn reduced(self) -> FrameRate {
        fn gcd(a: u32, b: u32) -> u32 {
            if b == 0 { a } else { gcd(b, a % b) }
        }
        match gcd(self.num, self.den) {
            0 | 1 => self,
            g => FrameRate::new(self.num / g, self.den / g),
        }
    }

    /// Parses a plain decimal such as `60.0`, `24`, `23.976` or `30.5`
    /// (no sign, no exponent, at most 6 decimals). A whole number is `n/1`; a
    /// value within 0.01 of `n * 1000/1001` is that exact NTSC rate (`119.88`
    /// is `120000/1001`); anything else is the decimal as a reduced rational
    /// (`30.5` is `61/2`). `None` if it is not a decimal or does not fit.
    pub fn from_decimal(s: &str) -> Option<FrameRate> {
        let s = s.trim();
        let (int, frac) = s.split_once('.').unwrap_or((s, ""));
        let digits = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
        if int.is_empty() || !digits(int) || !digits(frac) || frac.len() > 6 || int.len() > 9 {
            return None;
        }
        let scale = 10u64.pow(frac.len() as u32);
        let whole: u64 = int.parse().ok()?;
        let num = whole * scale
            + if frac.is_empty() {
                0
            } else {
                frac.parse().ok()?
            };
        if num.is_multiple_of(scale) {
            return Some(FrameRate::new(u32::try_from(num / scale).ok()?, 1));
        }
        let value = num as f64 / scale as f64;
        let n = (value * 1.001).round();
        if n >= 1.0 && (value - n * 1000.0 / 1001.0).abs() < 0.01 {
            // n is below 1.001e9 here (at most 9 integer digits), so the u64
            // product is exact; only the u32 rate can overflow.
            let num = u32::try_from(n as u64 * 1000).ok()?;
            return Some(FrameRate::new(num, 1001));
        }
        Some(FrameRate::new(u32::try_from(num).ok()?, u32::try_from(scale).ok()?).reduced())
    }

    /// Frames per second rounded to an integer (24 for 23.976, 30 for 29.97).
    pub fn nominal_fps(self) -> u32 {
        ((u64::from(self.num) + u64::from(self.den) / 2) / u64::from(self.den)).max(1) as u32
    }
}

/// How far two neighbouring clips on a track may overlap before it counts as
/// an overlap. Frame boundaries are rounded to whole nanoseconds, so the sum
/// `frame_to_ns(a) + frame_to_ns(b)` can differ from `frame_to_ns(a + b)` by
/// 1 ns; a clip that ends on a frame boundary can therefore "overlap" the
/// next clip, which starts on that same boundary, by 1 ns.
pub const EDGE_TOLERANCE: Ns = Ns(1);

/// A half-open time range `[start, end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Range {
    pub start: Ns,
    pub end: Ns,
}

impl Range {
    pub const fn new(start: Ns, end: Ns) -> Range {
        Range { start, end }
    }

    pub fn len(self) -> Ns {
        Ns(self.end.0.saturating_sub(self.start.0).max(0))
    }

    pub fn is_empty(self) -> bool {
        self.end <= self.start
    }

    pub fn contains(self, t: Ns) -> bool {
        self.start <= t && t < self.end
    }

    /// The overlapping part, or `None` if the ranges share no time.
    pub fn intersect(self, other: Range) -> Option<Range> {
        let r = Range::new(self.start.max(other.start), self.end.min(other.end));
        (!r.is_empty()).then_some(r)
    }

    pub fn overlaps(self, other: Range) -> bool {
        self.intersect(other).is_some()
    }
}

/// Why a time string could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid time {input:?}: {reason}")]
pub struct TimeParseError {
    pub input: String,
    pub reason: &'static str,
}

/// What the time parser accepts, for error messages.
const FORMS: &str = "expected a time like 1:02.5, 1:02:03, 00:01:02:15 (timecode), 90s or 12.5s (seconds) or 450f (frames)";

/// [`FORMS`] plus the hint for an input that looks like milliseconds.
const FORMS_MS: &str = "expected a time like 1:02.5, 1:02:03, 00:01:02:15 (timecode), 90s or 12.5s (seconds) or 450f (frames); 'ms' is not supported";

/// Parses user-entered time. Accepted forms:
/// `H:MM:SS(.mmm)`, `MM:SS(.mmm)`, `HH:MM:SS:FF` (frames, needs `rate`),
/// `12.5s` (seconds) and `450f` (frames). A leading `-` negates.
pub fn parse_time(input: &str, rate: FrameRate) -> Result<Ns, TimeParseError> {
    let err = |reason| TimeParseError {
        input: input.to_string(),
        reason,
    };
    let s = input.trim();
    let forms = if s.ends_with("ms") { FORMS_MS } else { FORMS };
    let (neg, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let ns: i128 = if let Some(n) = s.strip_suffix('f') {
        if n.contains('.') {
            return Err(err(
                "frame counts must be whole numbers: use 7f or a time like 0.125s",
            ));
        }
        let frames: i64 = digits(n)
            .ok_or_else(|| err("expected digits before 'f'"))?
            .try_into()
            .map_err(|_| err("number too large"))?;
        i128::from(rate.frame_to_ns(frames).0)
    } else if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.iter().any(|p| p.is_empty()) {
            return Err(err("empty field between ':' separators (like 1::2)"));
        }
        if parts.iter().any(|p| p.contains('-')) {
            return Err(err(
                "fields must not be negative; put one '-' at the front, like -1:05",
            ));
        }
        match parts.as_slice() {
            [m, sec] => {
                let m = digits(m).ok_or_else(|| err("minutes must be a whole number"))?;
                let sec = secs_field(sec).map_err(err)?;
                i128::from(m) * 60 * NS_PER_SEC + sec
            }
            [h, m, sec] => {
                let h = digits(h).ok_or_else(|| err("hours must be a whole number"))?;
                let m = digits(m).ok_or_else(|| err("minutes must be a whole number"))?;
                if m >= 60 {
                    return Err(err("minutes must be below 60"));
                }
                let sec = secs_field(sec).map_err(err)?;
                (i128::from(h) * 3600 + i128::from(m) * 60) * NS_PER_SEC + sec
            }
            [h, m, sec, ff] => {
                let all = [digits(h), digits(m), digits(sec), digits(ff)];
                let [Some(h), Some(m), Some(sec), Some(ff)] = all else {
                    return Err(err("bad timecode field"));
                };
                if m >= 60 || sec >= 60 || ff >= u64::from(rate.nominal_fps()) {
                    return Err(err("timecode field out of range"));
                }
                // Widened so that huge hour fields cannot overflow before the
                // range checks below.
                let secs = u128::from(h) * 3600 + u128::from(m) * 60 + u128::from(sec);
                let frames = secs * u128::from(rate.nominal_fps()) + u128::from(ff);
                let frames = i64::try_from(frames).map_err(|_| err("number too large"))?;
                i128::from(rate.frame_to_ns(frames).0)
            }
            _ => return Err(err("expected 2, 3 or 4 colon-separated fields")),
        }
    } else if let Some(n) = s.strip_suffix('s') {
        if let Some((_, f)) = n.split_once('.')
            && f.len() > 9
            && f.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(err("at most 9 decimal places are allowed in seconds"));
        }
        decimal_secs(n, false).ok_or_else(|| err(forms))?
    } else {
        return Err(err(forms));
    };
    if ns > i128::from(MAX_TIME.0) {
        return Err(err("time too large (the limit is 1000 hours)"));
    }
    let ns = if neg { -ns } else { ns };
    i64::try_from(ns)
        .map(Ns)
        .map_err(|_| err("number too large"))
}

/// The seconds field of a colon form: `S` or `S.fff`, below 60.
fn secs_field(s: &str) -> Result<i128, &'static str> {
    let whole = s.split_once('.').map_or(s, |(w, _)| w);
    if digits(whole).is_some_and(|w| w >= 60) {
        return Err("seconds must be below 60");
    }
    decimal_secs(s, true).ok_or("seconds must be a number like 5 or 5.25")
}

/// Parses an unsigned run of ASCII digits.
fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Parses `S` or `S.fff` (up to 9 fractional digits) to nanoseconds without
/// floats. With `below_60` the whole-seconds part must be under 60.
fn decimal_secs(s: &str, below_60: bool) -> Option<i128> {
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) => (w, f),
        None => (s, ""),
    };
    let whole = if whole.is_empty() && !frac.is_empty() {
        0
    } else {
        digits(whole)?
    };
    if below_60 && whole >= 60 {
        return None;
    }
    if frac.len() > 9 || (!frac.is_empty() && digits(frac).is_none()) {
        return None;
    }
    let frac_ns = if frac.is_empty() {
        0
    } else {
        digits(&format!("{frac:0<9}"))?
    };
    Some(i128::from(whole) * NS_PER_SEC + i128::from(frac_ns))
}

impl fmt::Display for Ns {
    /// Same as [`Ns::to_clock`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_clock())
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn speed_lengths_and_frames() {
        let four = Speed::times(4).unwrap();
        assert_eq!(four.to_timeline(Ns(10_000_000_000)), Ns(2_500_000_000));
        assert_eq!(four.to_source(Ns(2_500_000_000)), Ns(10_000_000_000));
        let half = Speed::new(1, 2).unwrap();
        assert_eq!(half.to_timeline(Ns(3)), Ns(6));
        assert_eq!(Speed::new(2, 4), Some(half), "reduced");
        assert_eq!(Speed::NORMAL.to_timeline(Ns(7)), Ns(7));
        // Whole frames: 75 timeline frames at 4x consume 300 source frames.
        assert_eq!(four.frames_to_source(75), 300);
        assert_eq!(four.frames_to_timeline(300), 75);
        // Rounds to nearest, floor variant rounds down.
        let three = Speed::new(3, 1).unwrap();
        assert_eq!(three.frames_to_timeline(10), 3);
        assert_eq!(three.frames_to_timeline(11), 4);
        assert_eq!(three.frames_to_timeline_floor(11), 3);
        assert_eq!(Speed::new(-1, 2), None);
        assert_eq!(Speed::new(1, 0), None);
        assert!(Speed::MIN.is_valid() && Speed::MAX.is_valid());
        assert!(!Speed { num: 4, den: 2 }.is_valid(), "not reduced");
    }

    #[test]
    fn speed_text() {
        let p = |t: &str| Speed::parse(t);
        assert_eq!(p("4"), Ok(Speed::times(4).unwrap()));
        assert_eq!(p("4x"), Ok(Speed::times(4).unwrap()));
        assert_eq!(p("2.5X"), Ok(Speed::new(5, 2).unwrap()));
        assert_eq!(p("1/2"), Ok(Speed::new(1, 2).unwrap()));
        assert_eq!(p("normal"), Ok(Speed::NORMAL));
        assert_eq!(p(" 0.25 x"), Ok(Speed::MIN));
        assert!(p("17").is_err() && p("0.2").is_err() && p("fast").is_err() && p("1/0").is_err());
        assert_eq!(Speed::times(8).unwrap().label(), "8x");
        assert_eq!(Speed::new(3, 2).unwrap().label(), "1.5x");
        assert_eq!(Speed::MIN.label(), "0.25x");
    }

    #[test]
    fn decimal_frame_rates() {
        let d = |s: &str| FrameRate::from_decimal(s);
        assert_eq!(d("60"), Some(FrameRate::new(60, 1)));
        assert_eq!(d("60.0"), Some(FrameRate::new(60, 1)));
        assert_eq!(d("24"), Some(FrameRate::new(24, 1)));
        assert_eq!(d("119.88"), Some(FrameRate::new(120000, 1001)));
        assert_eq!(d("23.976"), Some(FrameRate::new(24000, 1001)));
        assert_eq!(d("29.97"), Some(FrameRate::new(30000, 1001)));
        assert_eq!(d("59.94"), Some(FrameRate::new(60000, 1001)));
        assert_eq!(d("30.5"), Some(FrameRate::new(61, 2)));
        assert_eq!(d("0.001"), Some(FrameRate::new(1, 1000)));
        for bad in [
            "",
            ".",
            "-3",
            "1e3",
            "abc",
            "1.2.3",
            "1.1234567",
            "99999999999",
        ] {
            assert_eq!(d(bad), None, "{bad}");
        }
    }

    #[test]
    fn rates_reduce_by_gcd() {
        assert_eq!(FrameRate::new(480, 2).reduced(), FrameRate::new(240, 1));
        assert_eq!(
            FrameRate::new(60000, 1001).reduced(),
            FrameRate::new(60000, 1001)
        );
        assert_eq!(FrameRate::new(0, 0).reduced(), FrameRate::new(0, 0));
    }

    use super::*;
    use proptest::prelude::*;

    const RATES: [FrameRate; 7] = [
        FrameRate::new(24000, 1001),
        FrameRate::new(30, 1),
        FrameRate::new(30000, 1001),
        FrameRate::new(60, 1),
        FrameRate::new(60000, 1001),
        FrameRate::new(120, 1),
        FrameRate::new(240, 1),
    ];

    #[test]
    fn known_values() {
        let r = FrameRate::new(60000, 1001);
        assert_eq!(r.frame_to_ns(0), Ns(0));
        assert_eq!(r.frame_to_ns(1), Ns(16_683_333));
        assert_eq!(r.frame_to_ns(60000), Ns(1_001_000_000_000));
        assert_eq!(FrameRate::new(60, 1).frame_to_ns(1), Ns(16_666_667));
        assert_eq!(FrameRate::new(30, 1).frame_to_ns(30), Ns(1_000_000_000));
        assert_eq!(FrameRate::new(30000, 1001).frame_to_ns(1), Ns(33_366_667));
        assert_eq!(FrameRate::new(24000, 1001).frame_to_ns(1), Ns(41_708_333));
        assert_eq!(FrameRate::new(120, 1).frame_to_ns(1), Ns(8_333_333));
        // Ties round away from zero.
        assert_eq!(FrameRate::new(2_000_000_000, 1).frame_to_ns(1), Ns(1));
        assert_eq!(FrameRate::new(2_000_000_000, 1).frame_to_ns(-1), Ns(-1));
    }

    #[test]
    fn floor_and_round_near_boundaries() {
        let r = FrameRate::new(60000, 1001);
        assert_eq!(r.ns_to_frame_floor(Ns(16_683_333)), 1);
        assert_eq!(r.ns_to_frame_floor(Ns(16_683_332)), 0);
        assert_eq!(r.ns_to_frame_floor(Ns(-1)), -1);
        assert_eq!(r.ns_to_frame_round(Ns(8_000_000)), 0);
        assert_eq!(r.ns_to_frame_round(Ns(9_000_000)), 1);
        assert_eq!(r.snap(Ns(16_000_000)), Ns(16_683_333));
        assert_eq!(r.frame_duration_approx(), Ns(16_683_333));
        assert!(r.is_aligned(Ns(16_683_333)));
        assert!(!r.is_aligned(Ns(16_683_334)));
    }

    #[test]
    fn nominal_fps() {
        assert_eq!(FrameRate::new(24000, 1001).nominal_fps(), 24);
        assert_eq!(FrameRate::new(30000, 1001).nominal_fps(), 30);
        assert_eq!(FrameRate::new(60000, 1001).nominal_fps(), 60);
        assert_eq!(FrameRate::new(120, 1).nominal_fps(), 120);
    }

    #[test]
    fn ns_arithmetic() {
        let mut a = Ns(5) + Ns(3) - Ns(1);
        assert_eq!(a, Ns(7));
        a += Ns(1);
        a -= Ns(3);
        assert_eq!(-a, Ns(-5));
        assert_eq!(Ns::from_secs_f64(1.5), Ns(1_500_000_000));
    }

    #[test]
    fn serde_is_plain_integer() {
        assert_eq!(serde_json::to_string(&Ns(42)).unwrap(), "42");
        assert_eq!(serde_json::from_str::<Ns>("42").unwrap(), Ns(42));
    }

    #[test]
    fn range_ops() {
        let a = Range::new(Ns(10), Ns(20));
        let b = Range::new(Ns(15), Ns(30));
        let c = Range::new(Ns(20), Ns(30));
        assert_eq!(a.len(), Ns(10));
        assert!(a.contains(Ns(10)) && !a.contains(Ns(20)));
        assert_eq!(a.intersect(b), Some(Range::new(Ns(15), Ns(20))));
        assert!(a.overlaps(b));
        // Half-open: touching ranges do not overlap.
        assert!(!a.overlaps(c));
        assert_eq!(a.intersect(c), None);
        assert!(Range::new(Ns(5), Ns(5)).is_empty());
        assert_eq!(Range::new(Ns(9), Ns(5)).len(), Ns(0));
    }

    #[test]
    fn format_known() {
        let r = FrameRate::new(30, 1);
        assert_eq!(Ns(0).to_clock(), "0:00:00.000");
        assert_eq!(Ns(3_723_456_000_000).to_clock(), "1:02:03.456");
        assert_eq!(Ns(-1_500_000_000).to_clock(), "-0:00:01.500");
        assert_eq!(r.frame_to_ns(30 * 3723 + 7).to_timecode(r), "01:02:03:07");
    }

    #[test]
    fn parse_known() {
        let r = FrameRate::new(30, 1);
        let p = |s| parse_time(s, r).unwrap();
        assert_eq!(p("1:02:03"), Ns(3_723_000_000_000));
        assert_eq!(p("1:02:03.5"), Ns(3_723_500_000_000));
        assert_eq!(p("02:03"), Ns(123_000_000_000));
        assert_eq!(p("12.5s"), Ns(12_500_000_000));
        assert_eq!(p("45s"), Ns(45_000_000_000));
        assert_eq!(p("30f"), Ns(1_000_000_000));
        assert_eq!(p("-30f"), Ns(-1_000_000_000));
        assert_eq!(p("00:00:01:15"), Ns(1_500_000_000));
    }

    #[test]
    fn parse_errors() {
        let r = FrameRate::new(30, 1);
        for bad in [
            "",
            "abc",
            "12",
            "1:2:3:4:5",
            "1:75:00",
            "1:00:61",
            "00:00:00:30",
            "xs",
            "1.2.3s",
            "1:00:00.1234567890",
            "f",
        ] {
            assert!(parse_time(bad, r).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn parse_timecode_hours_near_integer_limits() {
        let r = FrameRate::new(30, 1);
        let reason = |s: &str| parse_time(s, r).unwrap_err().reason;
        // The 1000 hour limit itself.
        assert_eq!(
            parse_time("1000:00:00:00", r),
            Ok(Ns(1000 * 3600 * NS_PER_SEC as i64))
        );
        assert_eq!(
            reason("1000:00:00:01"),
            "time too large (the limit is 1000 hours)"
        );
        // At 30 fps an hour is 108_000 frames; 85401592933840 hours is the
        // most whose frame count fits an i64.
        assert_eq!(
            reason("85401592933839:00:00:00"),
            "time too large (the limit is 1000 hours)"
        );
        assert_eq!(
            reason("85401592933840:00:00:00"),
            "time too large (the limit is 1000 hours)"
        );
        assert_eq!(reason("85401592933841:00:00:00"), "number too large");
        // This many hours wraps a u64 frame count to 104_384 frames, a valid
        // looking 58 minutes, if the arithmetic is not widened.
        assert_eq!(reason("170803185867682:00:00:00"), "number too large");
        // u64::MAX / 3600 is the most hours whose seconds fit a u64.
        assert_eq!(reason("5124095576030430:59:59:29"), "number too large");
        assert_eq!(reason("5124095576030431:59:59:29"), "number too large");
        assert_eq!(reason("5124095576030432:00:00:00"), "number too large");
        assert_eq!(reason("18446744073709551615:59:59:29"), "number too large");
        assert_eq!(
            reason("18446744073709551616:00:00:00"),
            "bad timecode field"
        );
        // Frame counts around i64::MAX.
        assert_eq!(
            reason("9223372036854775807f"),
            "time too large (the limit is 1000 hours)"
        );
        assert_eq!(reason("9223372036854775808f"), "number too large");
    }

    #[test]
    fn decimal_rate_near_u32_limit() {
        // 4290676.32 is within 0.01 of 4294967 * 1000/1001, the largest NTSC
        // rate whose numerator fits a u32.
        assert_eq!(
            FrameRate::from_decimal("4290675.32"),
            Some(FrameRate::new(4_294_966_000, 1001))
        );
        assert_eq!(
            FrameRate::from_decimal("4290676.32"),
            Some(FrameRate::new(4_294_967_000, 1001))
        );
        assert_eq!(FrameRate::from_decimal("4290677.32"), None);
        assert_eq!(FrameRate::from_decimal("999999999.999"), None);
        assert_eq!(
            FrameRate::from_decimal("999999999"),
            Some(FrameRate::new(999_999_999, 1))
        );
        assert_eq!(FrameRate::from_decimal("9999999999"), None);
    }

    proptest! {
        #[test]
        fn frame_round_trip(ri in 0..RATES.len(), n in -8_640_000i64..=8_640_000) {
            let r = RATES[ri];
            // +-10 hours of frames at up to 240 fps is 8.64M frames.
            prop_assert_eq!(r.ns_to_frame_floor(r.frame_to_ns(n)), n);
            prop_assert_eq!(r.ns_to_frame_round(r.frame_to_ns(n)), n);
        }

        #[test]
        fn snap_idempotent_and_close(ri in 0..RATES.len(), t in -36_000_000_000_000i64..=36_000_000_000_000) {
            let r = RATES[ri];
            let s = r.snap(Ns(t));
            prop_assert_eq!(r.snap(s), s);
            // Within half a frame (+1 ns for rounding of the boundaries).
            prop_assert!((s.0 - t).abs() <= r.frame_duration_approx().0 / 2 + 1);
        }

        #[test]
        fn timecode_round_trip(ri in 0..RATES.len(), n in 0i64..=8_640_000) {
            let r = RATES[ri];
            let t = r.frame_to_ns(n);
            prop_assert_eq!(parse_time(&t.to_timecode(r), r).unwrap(), t);
        }

        #[test]
        fn clock_round_trip(ms in 0i64..=36_000_000) {
            let t = Ns(ms * 1_000_000);
            let r = RATES[1];
            prop_assert_eq!(parse_time(&t.to_clock(), r).unwrap(), t);
        }
    }

    #[cfg(test)]
    mod extreme_tests {
        use super::*;

        const R: FrameRate = FrameRate::new(60, 1);

        #[test]
        fn extreme_times_never_panic() {
            for rate in [R, FrameRate::new(60000, 1001), FrameRate::new(u32::MAX, 1)] {
                for t in [i64::MAX, i64::MAX - 1, i64::MIN, i64::MIN + 1, 0] {
                    let t = Ns(t);
                    let _ = rate.ns_to_frame_floor(t);
                    let _ = rate.ns_to_frame_round(t);
                    let _ = rate.snap(t);
                    let _ = t.to_timecode(rate);
                }
                for n in [i64::MAX, i64::MIN] {
                    let _ = rate.frame_to_ns(n);
                }
            }
            assert_eq!(Ns(i64::MAX) + Ns(1), Ns(i64::MAX));
            assert_eq!(Ns(i64::MIN) - Ns(1), Ns(i64::MIN));
        }

        #[test]
        fn huge_inputs_are_rejected_with_a_clear_error() {
            for s in [
                "9223372036.85s",
                "2562047:47:16.85",
                "9223372036854775807f",
                "18446744074f",
                "-9223372036.85s",
                "1001:00:00",
            ] {
                let e = parse_time(s, R).unwrap_err();
                assert!(e.reason.contains("too large"), "{s}: {e}");
            }
            assert!(parse_time("1000:00:00", R).is_ok());
        }

        #[test]
        fn bad_suffixes_list_the_accepted_forms() {
            for s in ["3000ms", "NaNs", "1e400s", "abc"] {
                let e = parse_time(s, R).unwrap_err().to_string();
                assert!(
                    e.contains("1:02.5") && e.contains("90s") && e.contains("450f"),
                    "{e}"
                );
            }
        }
    }

    #[test]
    fn r08_seconds_out_of_range_has_its_own_message() {
        let e = parse_time("1:60", FrameRate::new(30, 1)).unwrap_err();
        assert_eq!(e.reason, "seconds must be below 60");
        let e = parse_time("1:02:75.5", FrameRate::new(30, 1)).unwrap_err();
        assert_eq!(e.reason, "seconds must be below 60");
        assert_eq!(
            parse_time("1:xx", FrameRate::new(30, 1))
                .unwrap_err()
                .reason,
            "seconds must be a number like 5 or 5.25"
        );
    }

    #[test]
    fn t10_specific_reasons() {
        let r = FrameRate::new(30, 1);
        let reason = |s: &str| parse_time(s, r).unwrap_err().reason;
        assert_eq!(
            reason("7.5f"),
            "frame counts must be whole numbers: use 7f or a time like 0.125s"
        );
        assert_eq!(
            reason("1::2"),
            "empty field between ':' separators (like 1::2)"
        );
        assert_eq!(
            reason("1:-5"),
            "fields must not be negative; put one '-' at the front, like -1:05"
        );
        assert_eq!(reason("x:05"), "minutes must be a whole number");
        assert_eq!(reason("1:x:05"), "minutes must be a whole number");
    }

    #[test]
    fn t28_sub_ms_times_show_ns() {
        assert_eq!(Ns(-5).to_clock_exact(), "-5 ns");
        assert_eq!(Ns(1_500_000_000).to_clock_exact(), "0:00:01.500");
    }

    #[test]
    fn r16_ms_hint_only_for_ms_input() {
        let r = FrameRate::new(30, 1);
        for bad in ["abc", "NaNs", "bogus"] {
            let e = parse_time(bad, r).unwrap_err();
            assert!(!e.reason.contains("'ms'"), "{bad}: {}", e.reason);
        }
        let e = parse_time("500ms", r).unwrap_err();
        assert!(e.reason.contains("'ms' is not supported"), "{}", e.reason);
    }

    #[test]
    fn leading_dot_and_long_fractions() {
        let r = RATES[1];
        assert_eq!(parse_time(".5s", r).unwrap(), Ns(500_000_000));
        assert_eq!(parse_time("2.s", r).unwrap(), Ns(2_000_000_000));
        assert!(parse_time(".s", r).is_err());
        let e = parse_time("0.5000000000s", r).unwrap_err();
        assert!(e.to_string().contains("at most 9 decimal places"), "{e}");
        assert!(parse_time("0.500000000s", r).is_ok());
    }
}
