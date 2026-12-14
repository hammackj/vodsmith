//! The audio level meter beside the preview: the master mix at the
//! playhead, left and right, from the engine's [`vodsmith_engine::Meter`].
//!
//! Each channel shows its RMS as a solid bar and its peak as a thinner bar
//! over it, on a -60..0 dBFS scale (green to -18, yellow to -6, red above).
//! A peak-hold line stays for a moment, and the clip light at the top comes on
//! when a peak reaches full scale and stays lit for a few seconds (a click
//! turns it off). Bars fall smoothly instead of jumping to silence when play
//! stops.

use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, Rect, Sense, Stroke, Ui, pos2, vec2};
use vodsmith_engine::Level;

use crate::ui::theme;

/// Width the meter takes beside the preview, gap included.
pub const WIDTH: f32 = 34.0;
const GAP: f32 = 8.0;
/// The bottom of the scale; anything quieter shows as nothing.
pub const FLOOR_DB: f32 = -60.0;
/// A peak at or above this is a clip.
pub const CLIP_DB: f32 = -0.1;
/// How fast a bar falls, dB per second.
const FALL_DB_PER_S: f32 = 30.0;
const HOLD: Duration = Duration::from_millis(1500);
const CLIP_LIT: Duration = Duration::from_secs(3);
const CLIP_H: f32 = 8.0;

const GREEN: Color32 = Color32::from_rgb(0x3f, 0xb9, 0x50);
const YELLOW: Color32 = Color32::from_rgb(0xe3, 0xb3, 0x41);
const RED: Color32 = Color32::from_rgb(0xe5, 0x48, 0x4d);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Channel {
    rms: f32,
    peak: f32,
    hold: f32,
    held_at: Option<Instant>,
}

impl Default for Channel {
    fn default() -> Self {
        Channel {
            rms: FLOOR_DB,
            peak: FLOOR_DB,
            hold: FLOOR_DB,
            held_at: None,
        }
    }
}

/// What the meter shows, carried from frame to frame.
#[derive(Clone, Debug, Default)]
pub struct MeterState {
    channels: [Channel; 2],
    clipped_at: Option<Instant>,
    last: Option<Instant>,
}

/// `[left, right]` of a level: a mono mix shows on both.
fn stereo(v: &[f32]) -> [f32; 2] {
    let l = v.first().copied().unwrap_or(f32::NEG_INFINITY);
    [l, v.get(1).copied().unwrap_or(l)]
}

fn clamp_db(db: f32) -> f32 {
    if db.is_nan() {
        FLOOR_DB
    } else {
        db.clamp(FLOOR_DB, 0.0)
    }
}

impl MeterState {
    /// Takes the level at the playhead (`None`: silence or not playing).
    /// Returns whether the meter is still moving (needs another frame).
    pub fn update(&mut self, level: Option<&Level>, now: Instant) -> bool {
        let dt = self
            .last
            .map_or(0.0, |t| now.duration_since(t).as_secs_f32().min(0.25));
        self.last = Some(now);
        let fall = FALL_DB_PER_S * dt;
        let (peaks, rms) = match level {
            Some(l) => (stereo(&l.peak_db), stereo(&l.rms_db)),
            None => ([FLOOR_DB; 2], [FLOOR_DB; 2]),
        };
        let mut moving = false;
        for (i, c) in self.channels.iter_mut().enumerate() {
            let (p, r) = (clamp_db(peaks[i]), clamp_db(rms[i]));
            c.peak = p.max(c.peak - fall);
            c.rms = r.max(c.rms - fall);
            if peaks[i] >= CLIP_DB {
                self.clipped_at = Some(now);
            }
            if p >= c.hold || c.held_at.is_none_or(|t| now.duration_since(t) > HOLD) {
                c.hold = p.max(c.peak);
                c.held_at = Some(now);
            }
            moving |= c.peak > FLOOR_DB || c.rms > FLOOR_DB || c.hold > FLOOR_DB;
        }
        moving || self.clip_lit(now)
    }

    /// Whether the clip light is on.
    pub fn clip_lit(&self, now: Instant) -> bool {
        self.clipped_at
            .is_some_and(|t| now.duration_since(t) < CLIP_LIT)
    }

    /// The bars' current values, `[left, right]` of (rms, peak, hold) in dB.
    #[cfg(test)]
    pub fn shown(&self) -> [(f32, f32, f32); 2] {
        self.channels.map(|c| (c.rms, c.peak, c.hold))
    }
}

/// Where the meter goes beside a preview of `video` inside `slot`.
pub fn rect_beside(slot: Rect, video: Rect) -> Rect {
    let x = (video.right() + GAP).min(slot.right() - (WIDTH - GAP));
    Rect::from_min_max(pos2(x, video.top()), pos2(x + WIDTH - GAP, video.bottom()))
}

/// The height fraction (0 bottom, 1 top) of `db` on the scale.
fn frac(db: f32) -> f32 {
    (clamp_db(db) - FLOOR_DB) / -FLOOR_DB
}

/// Draws the meter in `rect`.
pub fn draw(ui: &mut Ui, rect: Rect, state: &mut MeterState) {
    let now = Instant::now();
    let resp = ui.interact(rect, ui.scope_id().with("level_meter"), Sense::click());
    if resp.clicked() {
        state.clipped_at = None;
    }
    let painter = ui.painter_at(rect.expand(1.0));
    let clip = Rect::from_min_size(rect.min, vec2(rect.width(), CLIP_H));
    painter.rect_filled(
        clip,
        CornerRadius::same(2),
        if state.clip_lit(now) {
            RED
        } else {
            theme::SURFACE
        },
    );
    let bars = Rect::from_min_max(pos2(rect.left(), clip.bottom() + 3.0), rect.max);
    let w = (bars.width() - 2.0) / 2.0;
    let y = |db: f32| bars.bottom() - frac(db) * bars.height();
    for (i, c) in state.channels.iter().enumerate() {
        let x0 = bars.left() + i as f32 * (w + 2.0);
        let lane = Rect::from_min_max(pos2(x0, bars.top()), pos2(x0 + w, bars.bottom()));
        painter.rect_filled(lane, CornerRadius::same(1), theme::SURFACE);
        // The peak in a dim colour, the RMS solid over it, each split into
        // the three zones.
        for (top, alpha) in [(c.peak, 110u8), (c.rms, 255u8)] {
            for (lo, hi, colour) in [
                (FLOOR_DB, -18.0, GREEN),
                (-18.0, -6.0, YELLOW),
                (-6.0, 0.0, RED),
            ] {
                if top <= lo {
                    continue;
                }
                let r = Rect::from_min_max(
                    pos2(lane.left(), y(top.min(hi))),
                    pos2(lane.right(), y(lo)),
                );
                painter.rect_filled(
                    r,
                    CornerRadius::ZERO,
                    colour.gamma_multiply(alpha as f32 / 255.0),
                );
            }
        }
        if c.hold > FLOOR_DB {
            let hy = y(c.hold);
            painter.line_segment(
                [pos2(lane.left(), hy), pos2(lane.right(), hy)],
                Stroke::new(2.0, Color32::WHITE),
            );
        }
    }
    // Ticks at 0, -6, -18 and -40 dB.
    for db in [0.0f32, -6.0, -18.0, -40.0] {
        let ty = y(db);
        painter.line_segment(
            [pos2(bars.left() - 3.0, ty), pos2(bars.left() - 1.0, ty)],
            Stroke::new(1.0, theme::TEXT_MUTED),
        );
    }
    resp.on_hover_text(
        "Audio level of the mix at the playhead (peak and RMS, dBFS). \
         The top light shows a clip; click to clear it.",
    );
}

#[cfg(test)]
mod tests {
    use vodsmith_core::time::Ns;

    use super::*;

    fn level(peak: f32, rms: f32) -> Level {
        Level {
            at: Ns::ZERO,
            peak_db: vec![peak],
            rms_db: vec![rms],
        }
    }

    #[test]
    fn bars_rise_at_once_and_fall_slowly() {
        let t0 = Instant::now();
        let mut m = MeterState::default();
        assert!(m.update(Some(&level(-6.0, -12.0)), t0));
        assert_eq!(m.shown()[0], (-12.0, -6.0, -6.0));
        assert_eq!(m.shown()[1], m.shown()[0], "mono shows on both");
        // 100 ms of silence: 3 dB lower, the hold stays.
        m.update(None, t0 + Duration::from_millis(100));
        let (rms, peak, hold) = m.shown()[0];
        assert!(
            (peak - -9.0).abs() < 0.01 && (rms - -15.0).abs() < 0.01,
            "{peak} {rms}"
        );
        assert_eq!(hold, -6.0);
        // Long after: everything is at the floor and nothing moves.
        let mut t = t0;
        for _ in 0..40 {
            t += Duration::from_millis(250);
            m.update(None, t);
        }
        assert_eq!(m.shown()[0], (FLOOR_DB, FLOOR_DB, FLOOR_DB));
        assert!(!m.update(None, t + Duration::from_millis(16)));
    }

    #[test]
    fn a_full_scale_peak_lights_the_clip_light_for_a_while() {
        let t0 = Instant::now();
        let mut m = MeterState::default();
        m.update(Some(&level(-1.0, -10.0)), t0);
        assert!(!m.clip_lit(t0));
        m.update(Some(&level(0.0, -3.0)), t0);
        assert!(m.clip_lit(t0 + Duration::from_secs(2)));
        assert!(!m.clip_lit(t0 + Duration::from_secs(4)));
    }
}
