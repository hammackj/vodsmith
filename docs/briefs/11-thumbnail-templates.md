# 11 – Series assets and thumbnail templates

Written 2026-10-24. Goal: when starting a new series, add the game logo and
the series logo, pick from a few layouts with anchored, sized slots, and get
the thumbnail either drawn by VODsmith directly or as a Krita file to finish
by hand. It also defines the left panel's Assets tab, which until then said
"Coming later".

This adds a third way to make an episode thumbnail, next to the existing
Krita flow (the series' Krita `.kra` template), which stays as it is:
1. **Template, native** (new, the default for a new series): VODsmith draws
   the thumbnail itself from a layout of slots. No Krita needed.
2. **Template, open in Krita** (new): the same layout written out as a
   layered `.kra` for hand work. It can become the series' Krita template.
3. **Series `.kra`** (the Krita flow, unchanged).

## Series assets (the Assets tab)
- Assets are reusable files that belong to the **series**, not the
  episode: logos, fonts, still images (overlays, backgrounds), music beds,
  intro and outro clips. They carry across every episode of the series.
- On disk: `<series>/assets/{images,fonts,audio,video}/`, copied in when
  added (the series folder stays self-contained, as it already does for
  logos). The two logos stay where they are (`logos/`) and are shown in the
  tab as the first two entries, with "Set as series logo" and "Set as game
  logo" on any image asset.
- Files are checked by content (images by decoding them, as `logos.rs`
  does; fonts by parsing them; audio and video by probing them). SVG is
  still refused (see `logos.rs`).
- The Assets tab: a grid grouped by kind with thumbnails (images), the
  font name drawn in that font (fonts) and the duration (audio and video);
  Add (file dialog or drop), Remove (with a confirmation if a template
  uses it), Reveal in folder. Audio and video assets can be dragged onto
  the timeline or media panel, which imports them into the episode like any
  other media. With no series, the tab says to open a project from
  a series.
- The series file lists nothing new: the folder is the list. Writes to the
  series folder are atomic, like other series writes; they are not
  `EditCommand`s, because the series is not the project (same as logos).

## Template model
- One template per series, in `series.vodsmith.json` as
  `thumbnail_layout: ThumbLayout | none` (serde default, no schema change
  for the series file beyond the new optional field).
- `ThumbLayout { size: (w, h), slots: Vec<Slot>, background: colour }`.
  The default size is 1920×1080 (typical `.kra` templates are 1920×1080 and
  a JPG at that size fits in 2 MB); 1280×720 can be chosen.
- `Slot { id, kind, anchor, offset: (x, y), width, z, visible }`:
  - `kind`: `Frame` (the episode's chosen frame, scaled to cover its box),
    `Image(AssetRef)` (`series_logo`, `game_logo` or a series image asset),
    `Text(TextSlot)` or `Panel(colour, opacity, corner radius)` (a flat
    block behind text, for the split layout).
  - `anchor`: one of nine points (top-left … bottom-right); the slot's own
    matching point sits on the canvas's anchor point, moved by `offset`.
  - `offset` and `width` are fractions of the canvas width/height, so a
    layout keeps its look at both sizes. Images keep their aspect; height
    follows from width.
  - `Frame` slots usually fill the canvas (anchor centre, width 1.0).
- `TextSlot { pattern, font: AssetRef, size, fill, outline: (width,
  colour), shadow: (offset, blur, colour) | none, uppercase, max_lines,
  align }`. `pattern` uses the series title placeholders (`{ep}`,
  `{ep:0N}`, `{ep_title}`, `{series}`, `{game}`, see `TITLE_PLACEHOLDERS`).
  `size` is in pixels at 1080 high (scaled with the canvas). Text is
  fitted by using the largest size between half and full `size` at which it
  fits the slot within `max_lines`, wrapping at word boundaries (bigger
  text wins). If it does not fit even at half size, it wraps at half size
  and the last line ends with "…"; a single word wider than the slot is cut
  with "…".
- The model lives in `vodsmith-core` (pure data plus layout maths: slot
  rectangles for a canvas size, text fitting is in the renderer). It has no
  image or font dependency.

## Layout presets
Picking a preset fills the slots; everything is editable afterwards.
- **Corner badge**: the frame fills the canvas,
  series logo top-left, game logo bottom-left (small), episode number
  top-right in a large bold font with a heavy outline.
- **Big title**: the frame fills the canvas, `{ep_title}` centred in the
  lower third, logos small in the top corners, the number in a badge.
- **Split**: the frame in the right 60 %, a dark panel on the left with
  the series logo, `{ep_title}` and the number stacked.
- **Clean**: the frame and the number only.

## Native renderer
- In `vodsmith-media`: compose the slots in z order onto an RGBA canvas and
  write `<project>/thumbnails/<name>_ep<NN>.jpg`, the same name the Krita
  flow uses, so the gallery cover and the series counters work unchanged.
  JPG quality drops until the file is ≤ 2 MB (reuse the Krita flow's logic).
- Images: `image` crate, Lanczos scaling. Text: `ab_glyph` (pure Rust;
  TTF/OTF; variable fonts at their default instance, a weight axis setting
  if `ab_glyph` supports it), outline by stroking the glyph coverage
  (dilate by the outline width), shadow by a blurred offset copy.
- Fonts come from series font assets. Adding a font from the system list
  (`fc-list`) copies the file into `assets/fonts/`.
- The same function draws the editor preview at a lower size, so what the
  editor shows is what gets exported.
- Per episode, the frame choice and its placement inside the `Frame` slot
  (pan and zoom, default cover-centre) plus optional text overrides (a
  different `{ep_title}` for the thumbnail) are kept in a sidecar,
  `<project>/thumbnails/<name>_ep<NN>.thumb.json`, so a re-export is
  repeatable. The project file does not change.

## Template editor
- Opened from the Assets tab ("Thumbnail layout") and from the series
  settings. A canvas at the template's aspect showing the live render with
  a sample frame (the last episode's frame, else a grey placeholder) and
  sample values (`{ep}` = the next episode).
- Click a slot to select it; drag to move (the offset snaps to the nine
  anchor points and the canvas centre lines, Alt disables snapping, as on
  the timeline); corner handles resize (aspect kept). A side list shows the
  slots in z order (drag to reorder, eye to hide, + to add Text, Image or
  Panel, Delete to remove); an inspector edits the selected slot (anchor
  picker as a 3×3 grid, font, size, colours, outline, shadow, pattern with
  the placeholder list).
- Changes are made on a copy: Save writes the series file, Cancel drops
  them; Ctrl+Z inside the editor undoes within the session.

## Per-episode flow
- The existing thumbnail picker (`ui/thumbpick.rs`) gains the
  template route: when the series has a layout and no Krita template, or
  the user picks "Template" in the picker, choosing a frame opens a small
  window with the render, pan/zoom of the frame, the thumbnail title
  override, and Export. Export writes the JPG (and the sidecar) and bumps
  the series counters like the Krita route.
- "Open in Krita" in the same window writes the layered `.kra` (below)
  next to the JPG and opens it in Krita.

## Layered `.kra` export
- Through headless `kritarunner`, like the Krita flow: a Python script builds a new
  document at the template size and adds, bottom to top, the frame as a
  paint layer (named `<frame file>.jpg`, so the Krita flow recognises it as a
  background), each image slot as a paint layer named after the slot, and
  each text slot as a vector layer from an SVG text element (font, size,
  fill, stroke) so the text stays editable. The episode number slot becomes
  a vector layer whose only text is the number, which is what the Krita flow looks
  for, so the exported `.kra` works as the series' Krita template ("Use as
  series Krita template" sets `thumbnail_template`).
- Panels become paint layers; shadows are baked into a paint layer under
  their text.
- Hermetic: the Krita child gets its own XDG dirs and a `ChildGuard`
  (as every Krita child process does).

## Agent and CLI
- `vodsmith thumbnail --template [--frame <path>] [--title <text>]` renders
  the template thumbnail; MCP `render_thumbnail { frame, title?, route? }`
  picks the route the way the editor does (`auto`): the layout when the series
  has one and no Krita template, else the Krita route. `--template` /
  `route: layout` and `--krita` force a route; `get_thumbnail_
  layout` returns the slots so the agent can say what the thumbnail will
  show. Editing the layout stays a user action.

## Out of scope (follow-ups)
- Per-episode slot edits beyond the frame placement and title text.
- Effects beyond outline and shadow (gradients, glow, image filters).
- Facecam slots (brief 07).
- Several layouts per series.
