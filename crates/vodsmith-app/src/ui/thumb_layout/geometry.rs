//! Pixel geometry of the thumbnail layout editor: slot rectangles,
//! corner handles, snapping, moves and corner resizes, all in canvas
//! pixels. Pure maths; the editor state and the preview work stay in the
//! parent module.

use vodsmith_core::thumblayout::{Slot, SlotKind};

/// Smallest slot width, fraction of the canvas.
pub(super) const MIN_FRACTION: f64 = 0.02;

/// Where a text slot's letters sit inside its slot: offset and size as
/// fractions of the slot's width, so they follow moves and resizes until
/// the next preview measures them again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ink {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Ink {
    /// Measured `bounds` (pixels of a `size` render) of `slot`.
    pub(super) fn measure(slot: &Slot, size: (u32, u32), bounds: [u32; 4]) -> Option<Ink> {
        let r = slot.rect(size, None);
        (r.w > 0.0).then(|| Ink {
            x: (f64::from(bounds[0]) - r.x) / r.w,
            y: (f64::from(bounds[1]) - r.y) / r.w,
            w: f64::from(bounds[2]) / r.w,
            h: f64::from(bounds[3]) / r.w,
        })
    }

    /// The letters' rectangle for a slot now at `r`.
    pub(super) fn place(self, r: PxRect) -> PxRect {
        PxRect {
            x: r.x + self.x * r.w,
            y: r.y + self.y * r.w,
            w: self.w * r.w,
            h: self.h * r.w,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub(super) const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    pub(super) fn right(self) -> bool {
        matches!(self, Corner::TopRight | Corner::BottomRight)
    }

    pub(super) fn bottom(self) -> bool {
        matches!(self, Corner::BottomLeft | Corner::BottomRight)
    }
}

/// A rectangle in canvas pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PxRect {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) w: f64,
    pub(super) h: f64,
}

impl PxRect {
    pub(super) fn contains(self, p: (f64, f64)) -> bool {
        p.0 >= self.x && p.0 <= self.x + self.w && p.1 >= self.y && p.1 <= self.y + self.h
    }

    pub(super) fn corner(self, c: Corner) -> (f64, f64) {
        (
            if c.right() { self.x + self.w } else { self.x },
            if c.bottom() { self.y + self.h } else { self.y },
        )
    }
}

pub(super) fn px_rect(slot: &Slot, canvas: (u32, u32), aspect: Option<f64>) -> PxRect {
    let r = slot.rect(canvas, aspect);
    PxRect {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}

// ------------------------------------------------------------ pure maths

/// The best shift (canvas pixels) that puts one of `edges` on one of
/// `lines` within `tol`, and the line it lands on.
fn snap_axis(edges: [f64; 3], lines: &[f64], tol: f64) -> Option<(f64, f64)> {
    let mut best: Option<(f64, f64)> = None;
    for e in edges {
        for &l in lines {
            let d = l - e;
            if d.abs() <= tol && best.is_none_or(|(b, _)| d.abs() < b.abs()) {
                best = Some((d, l));
            }
        }
    }
    best
}

/// Snap guides found while moving: canvas x lines and y lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Guides {
    pub(super) x: Vec<f64>,
    pub(super) y: Vec<f64>,
}

/// The slot's offset after moving it by `delta` canvas pixels from `start`.
/// With `snap` its edges and centre lines meet the canvas edges and centre
/// lines (the nine anchor points) within `tol` pixels.
#[cfg(test)]
fn moved_offset(
    start: &Slot,
    rect: PxRect,
    delta: (f64, f64),
    canvas: (u32, u32),
    snap: bool,
    tol: f64,
) -> ((f64, f64), Guides) {
    moved_offset_among(start, rect, delta, canvas, snap, tol, &[])
}

/// [`moved_offset`], also snapping to the edges and centre lines of
/// `others` (the other slots as drawn). `rect` is the dragged slot as drawn.
pub(super) fn moved_offset_among(
    start: &Slot,
    rect: PxRect,
    delta: (f64, f64),
    canvas: (u32, u32),
    snap: bool,
    tol: f64,
    others: &[PxRect],
) -> ((f64, f64), Guides) {
    let (cw, ch) = (f64::from(canvas.0), f64::from(canvas.1));
    let mut d = delta;
    let mut guides = Guides::default();
    if snap {
        let mut xs = vec![0.0, cw / 2.0, cw];
        let mut ys = vec![0.0, ch / 2.0, ch];
        for o in others {
            xs.extend([o.x, o.x + o.w / 2.0, o.x + o.w]);
            ys.extend([o.y, o.y + o.h / 2.0, o.y + o.h]);
        }
        let x = rect.x + d.0;
        if let Some((shift, line)) = snap_axis([x, x + rect.w / 2.0, x + rect.w], &xs, tol) {
            d.0 += shift;
            guides.x.push(line);
        }
        let y = rect.y + d.1;
        if let Some((shift, line)) = snap_axis([y, y + rect.h / 2.0, y + rect.h], &ys, tol) {
            d.1 += shift;
            guides.y.push(line);
        }
    }
    (
        (start.offset.0 + d.0 / cw, start.offset.1 + d.1 / ch),
        guides,
    )
}

/// The offset that puts a rectangle's top-left at `(x, y)` for `slot`'s
/// anchor, given the rectangle's size.
pub(super) fn offset_for(
    slot: &Slot,
    canvas: (u32, u32),
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> (f64, f64) {
    let (cw, ch) = (f64::from(canvas.0), f64::from(canvas.1));
    let (ax, ay) = slot.anchor.fraction();
    ((x - ax * cw + ax * w) / cw, (y - ay * ch + ay * h) / ch)
}

/// Resizes `start` by dragging `corner` to `pointer` (canvas pixels), the
/// opposite corner fixed and the aspect kept.
#[cfg(test)]
fn resized(
    start: &Slot,
    rect: PxRect,
    corner: Corner,
    pointer: (f64, f64),
    canvas: (u32, u32),
) -> Slot {
    resized_drawn(start, rect, rect, corner, pointer, canvas)
}

/// [`resized`] by a corner of `drawn` (the slot as drawn: a text slot's
/// letters) of the slot at `rect`: the slot scales about the opposite
/// corner of `drawn`.
pub(super) fn resized_drawn(
    start: &Slot,
    rect: PxRect,
    drawn: PxRect,
    corner: Corner,
    pointer: (f64, f64),
    canvas: (u32, u32),
) -> Slot {
    let (cw, ch) = (f64::from(canvas.0), f64::from(canvas.1));
    let fixed = drawn.corner(match (corner.right(), corner.bottom()) {
        (true, true) => Corner::TopLeft,
        (false, true) => Corner::TopRight,
        (true, false) => Corner::BottomLeft,
        (false, false) => Corner::BottomRight,
    });
    let ratio = drawn.h / drawn.w.max(1.0);
    let dx = (pointer.0 - fixed.0).abs();
    let dy = (pointer.1 - fixed.1).abs();
    // The drawn box's new width; the slot scales by the same factor.
    let k = dx
        .max(dy / ratio.max(0.01))
        .max(MIN_FRACTION * cw * drawn.w / rect.w.max(1.0))
        / drawn.w.max(1.0);
    let w = rect.w * k;
    let h = rect.h * k;
    let x = fixed.0 + (rect.x - fixed.0) * k;
    let y = fixed.1 + (rect.y - fixed.1) * k;
    let mut s = start.clone();
    s.width = w / cw;
    match &mut s.kind {
        SlotKind::Text(t) => {
            let k = w / rect.w.max(1.0);
            t.size *= k;
            t.outline.0 *= k;
            // Text height follows its size and line count.
            s.height = start.height.map(|_| h / ch);
        }
        SlotKind::Image(_) => s.height = start.height.map(|_| h / ch),
        SlotKind::Frame | SlotKind::Panel { .. } => s.height = Some(h / ch),
    }
    s.offset = offset_for(start, canvas, x, y, w, h);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::thumblayout::{AssetRef, Preset, ThumbLayout};

    fn layout() -> ThumbLayout {
        Preset::CornerBadge.build(AssetRef::Font("f.ttf".into()))
    }

    fn slot_of<'a>(l: &'a ThumbLayout, id: &str) -> &'a Slot {
        l.slots.iter().find(|s| s.id == id).unwrap()
    }

    #[test]
    fn move_snaps_edges_and_centres_within_tolerance() {
        let l = layout();
        let s = slot_of(&l, "series_logo");
        let r = px_rect(s, l.size, Some(1.0));
        // Dragging so the left edge ends 3 px from the canvas edge: snaps.
        let (off, g) = moved_offset(s, r, (-r.x + 3.0, 0.0), l.size, true, 8.0);
        assert!((off.0 * 1920.0).abs() < 1e-6, "{off:?}");
        assert_eq!(g.x, vec![0.0]);
        // Alt: no snapping.
        let (off, g) = moved_offset(s, r, (-r.x + 3.0, 0.0), l.size, false, 8.0);
        assert!((off.0 * 1920.0 - 3.0).abs() < 1e-6);
        assert!(g.x.is_empty());
        // Far from any line: untouched.
        let (_, g) = moved_offset(s, r, (200.0, 0.0), l.size, true, 8.0);
        assert!(g.x.is_empty());
    }

    #[test]
    fn centre_line_snaps() {
        let l = layout();
        let s = slot_of(&l, "series_logo");
        let r = px_rect(s, l.size, Some(1.0));
        let want = 960.0 - r.w / 2.0 - r.x + 4.0;
        let (off, g) = moved_offset(s, r, (want, 0.0), l.size, true, 8.0);
        let x = r.x + (off.0 - s.offset.0) * 1920.0;
        assert!((x + r.w / 2.0 - 960.0).abs() < 1e-6);
        assert_eq!(g.x, vec![960.0]);
    }

    #[test]
    fn resize_keeps_aspect_and_the_opposite_corner() {
        let l = layout();
        let s = slot_of(&l, "series_logo");
        let r = px_rect(s, l.size, Some(2.0));
        let out = resized(
            s,
            r,
            Corner::BottomRight,
            (r.x + r.w * 2.0, r.y + 5.0),
            l.size,
        );
        assert!((out.width - s.width * 2.0).abs() < 1e-9);
        let nr = px_rect(&out, l.size, Some(2.0));
        assert!((nr.x - r.x).abs() < 1e-6 && (nr.y - r.y).abs() < 1e-6);
        assert!((nr.w / nr.h - r.w / r.h).abs() < 1e-6);
        // From the top-left the bottom-right stays put.
        let out = resized(s, r, Corner::TopLeft, (r.x - 50.0, r.y - 50.0), l.size);
        let nr = px_rect(&out, l.size, Some(2.0));
        assert!(((nr.x + nr.w) - (r.x + r.w)).abs() < 1e-6);
        assert!(((nr.y + nr.h) - (r.y + r.h)).abs() < 1e-6);
    }

    #[test]
    fn text_resize_scales_the_size() {
        let l = layout();
        let s = slot_of(&l, "number");
        let r = px_rect(s, l.size, None);
        let out = resized(
            s,
            r,
            Corner::BottomLeft,
            (r.x - r.w / 2.0, r.y + r.h),
            l.size,
        );
        let (SlotKind::Text(a), SlotKind::Text(b)) = (&s.kind, &out.kind) else {
            panic!()
        };
        assert!((b.size / a.size - 1.5).abs() < 1e-6);
    }

    #[test]
    fn a_move_snaps_to_another_slots_edges_and_centre() {
        let l = layout();
        let s = slot_of(&l, "series_logo");
        let r = px_rect(s, l.size, Some(1.0));
        // Another slot whose left edge is at x = 700 and centre at y = 300.
        let other = PxRect {
            x: 700.0,
            y: 250.0,
            w: 200.0,
            h: 100.0,
        };
        let (off, g) = moved_offset_among(
            s,
            r,
            (700.0 - r.x + 5.0, 300.0 - (r.y + r.h / 2.0) - 4.0),
            l.size,
            true,
            8.0,
            &[other],
        );
        let x = r.x + (off.0 - s.offset.0) * 1920.0;
        let y = r.y + (off.1 - s.offset.1) * 1080.0;
        assert!((x - 700.0).abs() < 1e-6, "left edges line up: {x}");
        assert!((y + r.h / 2.0 - 300.0).abs() < 1e-6, "centres line up: {y}");
        assert_eq!((g.x, g.y), (vec![700.0], vec![300.0]));
    }

    #[test]
    fn a_text_slot_resizes_about_its_letters() {
        let l = layout();
        let s = slot_of(&l, "number");
        let r = px_rect(s, l.size, None);
        // The letters fill the right half of the slot, a little in from its top.
        let ink = Ink {
            x: 0.5,
            y: 0.05,
            w: 0.4,
            h: 0.3,
        };
        let drawn = ink.place(r);
        // Dragging the letters' top-left corner out to double their width.
        let out = resized_drawn(
            s,
            r,
            drawn,
            Corner::TopLeft,
            (drawn.x - drawn.w, drawn.y - drawn.h),
            l.size,
        );
        let (SlotKind::Text(a), SlotKind::Text(b)) = (&s.kind, &out.kind) else {
            panic!()
        };
        assert!((b.size / a.size - 2.0).abs() < 1e-6);
        let after = ink.place(px_rect(&out, l.size, None));
        let (br, bb) = (drawn.x + drawn.w, drawn.y + drawn.h);
        assert!(
            ((after.x + after.w) - br).abs() < 1e-6,
            "the right edge stays"
        );
        assert!(((after.y + after.h) - bb).abs() < 1e-6, "the bottom stays");
        assert!((after.w - drawn.w * 2.0).abs() < 1e-6);
    }
}
