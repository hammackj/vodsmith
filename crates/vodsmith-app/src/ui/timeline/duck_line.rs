//! The ducking envelope drawn on the lane of the track it acts on.
//! A thin line from the top of the lane (unity) down to the ducked level, so
//! it is clear when the music dips under the voice. A voice-over boost is
//! drawn the same way on a scale up to the most a boost may add, so its line
//! sits low and rises while the game speaks.

use egui::{Painter, Pos2, Stroke, pos2};
use vodsmith_core::effect::{EffectOwner, EffectParam};
use vodsmith_core::model::Project;

use super::geometry::{LaneLayout, TimelineView};
use crate::ui::theme;

/// Space kept above unity and below silence inside a lane.
const PAD: f32 = 5.0;

/// The line's points for `keys`, canvas-relative, held flat before the first
/// key and after the last one (out to `view.header_w` and `view.width`).
/// The lane's height is gain `0 ..= full`.
pub fn polyline(
    keys: &[vodsmith_core::effect::Key],
    view: &TimelineView,
    lane: &LaneLayout,
    full: f64,
) -> Vec<(f32, f32)> {
    let y_for = |gain: f64| {
        let top = lane.top + PAD;
        let bottom = lane.bottom() - PAD;
        bottom - (bottom - top) * (gain / full).clamp(0.0, 1.0) as f32
    };
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(keys.len() + 2);
    out.push((view.header_w, y_for(first.value)));
    out.extend(keys.iter().map(|k| (view.x_for(k.at), y_for(k.value))));
    out.push((view.width, y_for(last.value)));
    // A key scrolled off to the left or right can land beyond the edge
    // points; keep the line left to right (egui clips what is not visible).
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// Draws every track's duck and boost envelope. `origin` is the canvas's
/// top-left.
pub fn draw(painter: &Painter, view: &TimelineView, project: &Project, origin: Pos2) {
    for e in &project.effects {
        let EffectOwner::Track(t) = e.owner else {
            continue;
        };
        if !e.enabled {
            continue;
        }
        let (keys, full, colour) = if let Some(k) = e.keys_of(EffectParam::Duck) {
            (k, 1.0, theme::PLAYHEAD)
        } else if let Some(k) = e.keys_of(EffectParam::Boost) {
            (k, vodsmith_core::effect::GAIN_MAX, theme::WAVE_GAME)
        } else {
            continue;
        };
        let Some(lane) = view.lane_for_track(t) else {
            continue;
        };
        let pts: Vec<Pos2> = polyline(keys, view, lane, full)
            .into_iter()
            .map(|(x, y)| pos2(origin.x + x, origin.y + y))
            .collect();
        painter.add(egui::Shape::line(
            pts,
            Stroke::new(1.5, colour.gamma_multiply(0.9)),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::effect::Key;
    use vodsmith_core::time::Ns;

    fn secs(n: i64) -> Ns {
        Ns(n * 1_000_000_000)
    }

    #[test]
    fn the_line_drops_with_the_envelope() {
        let mut view = TimelineView::new(vodsmith_core::time::FrameRate::new(30, 1));
        view.ns_per_px = 10_000_000.0; // 100 px per second
        view.width = 2000.0;
        let lane = LaneLayout {
            kind: super::super::geometry::LaneKind::Track(vodsmith_core::model::TrackId(3)),
            top: 100.0,
            height: 40.0,
        };
        let keys = [
            Key {
                at: secs(1),
                value: 1.0,
            },
            Key {
                at: secs(2),
                value: 0.25,
            },
            Key {
                at: secs(4),
                value: 0.25,
            },
            Key {
                at: secs(5),
                value: 1.0,
            },
        ];
        let pts = polyline(&keys, &view, &lane, 1.0);
        assert_eq!(pts.len(), 6);
        assert!(pts.windows(2).all(|w| w[0].0 <= w[1].0), "left to right");
        let unity = pts[1].1;
        let ducked = pts[2].1;
        assert!(ducked > unity, "ducked is lower on the screen");
        assert!((unity - 105.0).abs() < 1e-3, "unity is near the lane top");
        assert!(polyline(&[], &view, &lane, 1.0).is_empty());
        // A boost on a 4x scale: unity a quarter up, 2x halfway up.
        let boost = [
            Key {
                at: secs(1),
                value: 1.0,
            },
            Key {
                at: secs(2),
                value: 2.0,
            },
        ];
        let pts = polyline(&boost, &view, &lane, 4.0);
        assert!((pts[1].1 - (135.0 - 30.0 * 0.25)).abs() < 1e-3, "{pts:?}");
        assert!((pts[2].1 - (135.0 - 30.0 * 0.5)).abs() < 1e-3, "{pts:?}");
    }
}
