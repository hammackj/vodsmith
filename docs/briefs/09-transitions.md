# 09 – Transitions and video fades

Written 2026-10-24: dissolves and fades for clips. Extends brief 04 ("Operations":
fade in/out was audio only) and brief 02 (engine).

## What the user gets
- **Video fade in / fade out** on a clip: from and to black on video tracks,
  from and to transparent on overlay tracks (titles). Linked audio fades
  with it by default (one undo step).
- **Transitions at a cut** between two adjacent clips on the same video
  track:
  - **Dissolve** (cross-dissolve): the outgoing picture blends into the
    incoming one.
  - **Dip to black**: the outgoing clip fades to black, the incoming one fades
    up from black.
  Linked audio crossfades over the same span by default.
- Default duration 1 s (editor setting), frame-aligned, changeable by
  dragging or typing.

## Model
- Clip `fade_in` / `fade_out` already exist on every clip but only
  audio clips can set them. A new `SetClipFades` command sets them on video
  and overlay clips; `SetClipAudio` stays audio-only.
- `Project.transitions: Vec<Transition>` (schema 7; older files load with
  none): `{ id, track, left: ClipId, right: ClipId, kind, duration }`.
  - The two clips must be on the same video track and adjacent
    (`left.end == right.start`).
  - **Centred on the cut, no ripple.** The timeline length does not change.
    A dissolve uses `duration/2` of extra source ("handles") after the left
    clip's out point and before the right clip's in point. With too little
    handle, the duration is clamped (a note says so); with no handle on a
    side, a dissolve is refused and dip to black is offered (it needs no
    handles).
  - **Edits keep transitions valid.** Any edit after which a transition's
    clips are no longer adjacent, or no longer exist, removes that
    transition in the same command (undo restores it), with a note. A trim
    that keeps them adjacent clamps the duration to the new handles. A split
    of the left clip moves the transition to the new right-hand piece.
  - Commands: `AddTransition`, `SetTransition` (kind, duration),
    `RemoveTransition`. All record their author.
- Overlap is still never stored. The overlap a dissolve needs exists only in
  the engine's GES timeline.

## Engine
- Video fades: a linear control binding on the video source's `alpha`
  child property over GES's black background (overlay tracks: over the
  layers below).
- Dissolve: in the GES timeline only, the left clip is extended by its
  share and the right clip starts early by its share (inpoint moved back).
  The left clip is stacked above the right one (`zorder`) and its `alpha`
  fades out linearly over the overlap, giving `(1-w)·left + w·right`.
  Auto-transition stays off. (Decided 2026-10-24: GES 1.28's
  `crossfade` transition clip ramps both sources, so the outgoing picture
  weighs `(1-w)²` and the midpoint is not 50/50; measured and rejected.)
- Dip to black: no overlap; left clip fades out over `duration/2`, right
  clip fades in over `duration/2`.
- Audio crossfade for linked audio: same geometry with volume fades.
- Preview and render use the same timeline build (as today).

## Not in scope
- Wipes, slides and other GES transition types (the kind enum leaves room).
- Transitions on audio-only cuts without video, and between clips on
  different tracks.
- Easing curves other than linear.
