# 10 – Shorts

Design for brief 07's "Shorts" section ("Select a range (or let the agent
propose highlights), export 9:16 at 1080×1920 with a crop window I can
position and keyframe, optional burned-in captions from the transcript. Max
60 s by default; length is configurable."). Before this the top bar's Shorts
button was a disabled placeholder.

## Model
- A **short** belongs to the episode and is cut from the episode's edited
  timeline (not the raw recordings), so cuts, transitions, titles and the
  audio mix carry over.
- `Project.shorts: Vec<Short>` (schema 8): `{ id, name, range (timeline
  ns), crop: Vec<CropKey>, captions: CaptionStyle | none, created_by }`.
  `CropKey { at (ns, relative to the short's start), x: f64 }`: the
  horizontal centre of the 9:16 window as a fraction of the frame width,
  clamped so the window stays inside the frame. Linear between keys; one
  key = static. Full source height is always used (2560×1440 → an 810×1440
  window, scaled to 1080×1920).
- Length limit: default 60 s, per-user setting; a longer range is refused
  with the limit in the message (YouTube allows up to 3 min; the
  default is 60 s).
- Edits to the episode timeline after a short is made: the short keeps its
  timeline range; if the timeline gets shorter than the range end, the
  range is clamped (a note), like transitions in brief 09.
- Commands (undoable, author recorded): `AddShort`, `EditShort` (name,
  range, captions), `SetCropKeys`, `RemoveShort`.

## Render
- Renders the timeline range through the same GES build as the main export,
  then crops (keyframed) and scales to 1080×1920, same codec family as the
  main export (H.264, NVENC through the shared GPU encoder permit).
- Burned-in captions: from the mic transcript remapped to the edited
  timeline (the same mapping as the SRT export), drawn in the lower third, large, word-group
  lines (≤ 2 lines, ≤ 32 chars per line), white with a dark outline.
- Output: `<exports>/<name>/shorts/<short name>.mp4`, plus a cover frame JPG.

## Editor
- The Shorts button opens a Shorts panel: list of the episode's shorts,
  "New short from In/Out" (or from the selected clips), render, open folder.
- Editing a short shows a 9:16 frame over the preview: drag it sideways to
  set the crop at the playhead (adds or moves a key), keys shown as
  diamonds on a strip under the preview, a toggle to preview the cropped
  result full-size.

## Agent
- MCP/CLI/API: list, add, edit, set crop keys, remove, render.
- `suggest_shorts`: candidate highlight ranges ≤ the limit, from game log
  events (kills, loot, deaths), transcript energy and activity, each with a
  reason; the agent proposes, the user accepts (as suggested cuts work).

## Not in scope
- Face-cam tracking or auto-reframing, split-screen layouts, uploading.
