# 04 – Timeline editing brief

## Tracks
V1 Gameplay, O1 Overlay/titles, A1 Mic, A2 Game audio, plus add/remove
tracks. Audio tracks from one recording stay linked to their video clip
unless I unlink them.

## Operations (all as EditCommands with undo)
- Split at playhead (S), ripple delete, lift delete, trim in/out (with ripple
  modifier), move clip, slip, duplicate, link/unlink audio.
- Accept/reject a suggested cut; accept/reject all in a range; accept all
  above a confidence.
- Mute/solo/volume per track; volume per clip; fade in/out (video fades and
  transitions: brief 09).
- Markers: add, rename, delete; chapter markers are a marker type.
- Snapping to playhead, clip edges, markers and game events.

## Interaction
- J/K/L shuttle, space play/pause, arrow keys frame step, up/down jump to
  previous/next edit point, shift+up/down jump to previous/next game event.
- Click a transcript line to seek; select transcript text to select that
  time range on the timeline; delete selected transcript text = ripple
  delete that range (text-based editing).
- Mouse wheel zoom on timeline, horizontal scroll, zoom to fit.

## Undo
- Unlimited undo/redo for the session; journal saved alongside the project
  so undo survives restarts.
- Agent edits are grouped: one agent request = one undo step.
