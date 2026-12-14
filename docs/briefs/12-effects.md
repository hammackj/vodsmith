# 12 – Effects and finishing tools

Written 2026-10-24: ten features familiar from CapCut, Premiere and
Kdenlive. These are auto-ducking, voice cleanup, blur/censor boxes, speed
changes, series intro/outro, image overlays, punch-in zoom, animated
captions for Shorts, J/L cuts and basic colour, plus two common audio
presets carried over from a Kdenlive workflow: **"-45 %" to lower music**
and **"+1" to boost the voice**.

## Common ground: effects on clips and tracks
- Projects gain an ordered effect list (`Project.effects: Vec<Effect>`,
  schema 9); each effect names its owner (`EffectOwner::Clip | Track`)
  and the order within an owner is the list order. (Decided when building
  the foundation: keeping effects off the `Clip`/`Track` structs avoided touching ~120
  literals; moving them onto the structs later is mechanical.) An `Effect` is `{ id, owner, enabled, params (tagged by kind), keys }`. `kind`
  is a closed enum, so the engine knows every effect and the project file
  never stores raw GStreamer pipelines. `keys` are optional keyframes per
  animatable parameter (ns relative to the clip, linear).
- The engine maps each kind to a `GESEffect` bin on the clip or track
  element. Keyframes are driven through control bindings, the same
  persistent-binding pattern as fades (attach once, rewrite points,
  auto-clamp off).
- Commands (undoable, author recorded): `AddEffect`, `EditEffect`
  (params, enabled), `SetEffectKeys`, `RemoveEffect` and `MoveEffect`
  (order). Apply/undo tests as for every command.
- The inspector gets an Effects section for the selected clip or track:
  the list with enable toggles, add from a menu, reorder by drag, and
  each kind's parameter controls.
- The CLI, API and MCP get `effect list|add|edit|remove` so the agent can
  use every effect below.
- Installed elements on the target machines (checked 2026-10-24):
  `webrtcdsp`, `audiodynamic`, `audiocheblimit`, `equalizer-10bands`,
  `scaletempo`, `pitch`, `videorate`, `gaussianblur`,
  `frei0r-filter-pixeliz0r`, `videobalance` and `compositor`.
  `audiornnoise`, `lut3d` and `pixelate` are **not** installed. Design
  around that: no hard dependency on them.

## 1. Audio presets (carried over from Kdenlive)
- A **gain preset** is a named gain change: `Lower music: -45 %` and
  `Voice boost: +1 dB` are built in. Kdenlive's "-45 %" is a volume of
  55 %, i.e. ×0.55 ≈ -5.2 dB. "+1" is read as +1 dB. Both are shown in
  dB and in %, and both are editable.
- A preset applies to the selected clips, or to a track, as one undo step.
  It multiplies the existing gain, so it does not simply replace it.
- **Role defaults:** per user, "new episodes start with Music at -45 %
  and Mic at +1 dB". The defaults are applied as track gain when an
  episode's tracks are created by role, so no clip needs
  touching. They are editable in Settings, and off when unset.
- Users can add their own presets (name and gain). They are stored with
  the other per-user settings.

## 2. Auto-ducking
- Per track (normally Music, optionally Game): "Duck under the mic" with
  an amount (default -12 dB), attack 150 ms, release 400 ms and hold
  300 ms.
- It is computed from the mic's speech, using the speech/silence analysis
  that already exists and mapped to the timeline. The result is
  the track's ducking envelope. It is rendered as volume keyframes on a
  ducking effect (kind `Duck`) whose keys are generated, not hand-set.
  It is regenerated when the timeline or the mic analysis changes.
- The envelope is drawn on the track's lane. "Bake to keyframes" turns it
  into editable keys for hand fixes.
- It composes with gain presets: duck gain × track gain × clip gain.

## 3. Voice cleanup (mic)
- Effect kind `VoiceCleanup { noise: off|low|moderate|high|very_high,
  gate, compressor: preset, eq: preset }` built from `webrtcdsp`
  (noise suppression and gain control only: no echo cancel, so no probe
  needed), `audiodynamic` (compressor/gate) and `equalizer-10bands`
  (presets: "Voice clarity", "De-boom", "Flat").
- `webrtcdsp` needs a 48 kHz, 10 ms-frame format. The bin converts in
  and out (`audioconvert ! audioresample`). The ticket starts with a check
  that it works inside a GES effect bin in preview and render. If it
  doesn't, fall back to gate + compressor + EQ and note it.
- One-click "Clean up voice" on the Mic track applies the default chain.
- **Result of the `webrtcdsp` check: it works**, so the chain ships
  with it. In a GES effect bin (`audioconvert ! audioresample ! capsfilter
  S16LE/48 kHz ! webrtcdsp echo-cancel=false noise-suppression=true
  noise-suppression-level=… gain-control=false high-pass-filter=false
  voice-detection=false ! audioconvert ! audioresample`) it negotiated caps
  in the preview graph and in the final render, added no latency or length
  change, and did not crash. On a synthetic speech-like signal over white
  noise (gap floor -34 dB) `high` lowered the floor by 15.3 dB in the
  preview and 15.3 dB in the render; disabling the effect gave the original
  floor back. AGC is left off: it pumps the level on a mixed timeline, and
  the compressor does the levelling. A toggle or a choice changes the bin,
  so the engine rebuilds the clip (`bypass_by_value: false`).
- Chain order: noise suppression, gate (`audiodynamic` expander at -36 dBFS,
  4x), EQ, compressor. Compressor presets (`audiodynamic`, threshold /
  ratio): gentle 0.25 / 0.6, strong 0.12 / 0.3. EQ presets (dB for 29, 59,
  119, 237, 474, 947, 1889, 3770, 7523, 15011 Hz): voice clarity
  `-12 -9 -4 -2 -3 0 +2 +4 +2 +1`; de-boom `-12 -10 -7 -4 -1.5 0 0 0 0 0`.
  "Clean up voice" uses noise moderate, no gate, compressor gentle, EQ voice
  clarity. "Add" in the inspector starts with everything off.

## 4. Blur and censor boxes
- A **censor** is an effect on the video track over a timeline range:
  `Censor { range, keys: Vec<RectKey{at, x, y, w, h}>, style:
  blur(strength)|pixelate(size)|solid(colour) }`. Rects are fractions of
  the frame. It sits on the track rather than on a clip, so it stays put
  across cuts.
- Engine: a cropped copy of the region with `gaussianblur` or
  `frei0r-filter-pixeliz0r` applied, composited back with `compositor`
  at the animated position. Solid is a coloured box.
- Editor: draw a box on the preview at the playhead. Dragging and resizing
  adds keys, and a key strip works like the Shorts crop strip.
  Shorts render censors too, since they are in the timeline.
- As built: the range lives in the params (`start`, `end`) beside
  the static box and style; the four box values are the animated
  parameters `box_x/y/w/h`, so the generic keys commands animate them. The
  engine does not use a per-clip effect (it would disable the clip's
  positioner, which the Shorts crop and fades rely on) but one
  `GESEffectClip` per censor over its range, whose bin draws the box into the
  alpha channel of a copy of the frame (`alphaspot`, fractions of the frame)
  over the untouched picture.
- As built (later fix): the censor used to hide the layers above it (titles,
  overlays) and the zoom, crop and fades of the clip under it. Cause: GES does
  not place a source on the compositor directly. The source's frame
  positioner stamps each frame with a `GESFrameCompositionMeta` (alpha,
  posx/posy/width/height, `zorder = G_MAXUINT - priority`), and the smart
  mixer copies the meta of the waiting frame onto each compositor pad. The
  censor's bin builds new frames, which carry no meta, so its pad kept the
  default `zorder` (1, 2, ...), which the compositor compares as a signed
  difference and so sorts above every source (4294967292 for an overlay), and
  default geometry. Evidence: a dump of the pads showed `zorder` 2 against
  4294967292 and no geometry; forcing the effect pad to 4e9 made the overlay
  appear. The fix is `engine/src/censor/carry.rs`: probes on the bin copy the
  placement of each input frame onto the matching output frame, so the mixer
  treats the bin's output as the source it replaced (same layer, geometry,
  alpha). This also made the bin's own crop for Shorts unnecessary (removed):
  the Short's crop, a zoom and the fades now come from the same meta as for
  an uncensored clip. The box is in the source frame, so a zoom magnifies it
  with the picture (2x around the corner: the box doubles in position and
  size). A censor on an overlay track sits on the topmost video track's layer
  (an effect clip works on the one source right below it, and an overlay image
  run through the bin was stretched); it covers the video, not the overlays.

## 7. Image overlays
- An overlay is a clip on an overlay video track (above the main video):
  an image asset with position/scale keys, opacity, fade in/out and a
  duration. It behaves like a title clip on the timeline.
- Built-in placements are watermark (corner, low opacity, whole episode)
  and corner card (slides in for N seconds). A "Subscribe card" preset
  uses any series image asset.
- As built: an overlay is a clip with `ClipContent::Image { image,
  place, keys }` (no asset, like a title; `Clip::is_title()` is true for both,
  `is_image()` tells them apart), so move, trim, split, duplicate, delete and
  fades work as for titles. `place` is the picture's top-left corner and
  width as fractions of the frame (height follows the picture's shape) plus
  an opacity; `keys` are linear position keys (`at` relative to the clip,
  `x y w`), which is how the corner card slides. Opacity is not keyed: it is
  the level the fades ramp to. Commands: `AddOverlay` and `EditOverlay`.
  The presets are pure data in `vodsmith_core::overlay` (watermark: top
  right, 12 % wide, 35 % opaque, the whole episode; corner card: 22 % wide,
  slides in and out over 0.5 s; subscribe card: 25 % wide); the image is
  stored as a file path (a series asset is looked up by name when placed).
  `overlay::add_command` puts the overlay on the first overlay track that is
  free over its range, or makes one in a `Batch` (one undo step).
- Engine: a `GESUriClip` on the picture; `posx posy width height` carry one
  persistent control binding each (`engine/src/overlay.rs`), `alpha` is the
  opacity times the fades through the existing mix binding. Place and key
  edits rewrite the points in place; a new image rebuilds the clip.
- Overlays under a censor: an overlay on a layer above an active
  censor stays visible and in place, and one on a lower overlay track keeps its
  pad geometry (see the censor's "As built" in section 4). Tests:
  `a_censor_over_the_video_does_not_touch_an_overlay_above_it`,
  `an_overlay_inside_a_censor_box_stays_on_top` and
  `an_overlay_under_a_censor_on_a_higher_overlay_track_is_placed_right`.
- Agent access: `add_overlay` and `edit_overlay` (API, MCP, `vodsmith overlay
  add|edit`); fades are `set_clip_fades`. Shorts hide overlays with the
  titles when "hide titles" is set, and otherwise draw them unreframed on
  the 1080x1920 canvas.

## 8. Punch-in zoom
- Effect kind `Zoom { keys: Vec<ZoomKey{at, scale, cx, cy}> }` on a clip:
  scale ≥ 1 around a centre point, keyframed and eased (linear in the
  first ticket). It uses the existing reframe path (`posx/posy/width/
  height` bindings used by the Shorts crop).
- Editor: "Punch in here" at the playhead adds a 1.3× zoom on the
  selected region for N seconds with quick ease in and out. You drag the
  centre on the preview.
- The highlight scorer (as used for Shorts) can suggest punch-ins at event
  peaks. These are shown as suggestions the user accepts.
- As built: a censor over a zoomed clip keeps the zoom (preview,
  export and Shorts); the `PunchIn` note that said otherwise is gone.

## 9. Animated captions for Shorts
- `CaptionStyle` (brief 10) gains `style: lines|words`. In `words` style,
  the current word is highlighted (colour plus slight scale) and 1–3 word
  groups are shown, CapCut style, using whisper's word timings (they are
  in the transcript).
- Engine: one title clip per word group, with the highlight as a second
  styled text over the active word. Pango markup is used per group, and
  the text layout in a group is kept stable.

## 10. J and L cuts
- Linked audio and video may now have different edges at a cut. A
  J cut starts the audio before its video; an L cut carries the audio past
  its video end. Before this, linked clips shared edges.
- Commands: `SetAudioLead { clip, lead_ns }` and `SetAudioTail { clip,
  tail_ns }`. They trim the linked audio clip under the neighbour,
  needing source handles like transitions do. Undo works as usual.
- Editor: Alt-drag (or a modifier chosen to fit the existing keymap) on a
  linked clip's audio edge moves only the audio edge. The cut shows a
  J/L marker.

## 11. Basic colour
- Effect kind `Colour { brightness, contrast, saturation, hue, gamma }`
  via `videobalance` (gamma via `gamma` if installed, else omitted).
  It is per clip or per track, with copy/paste of the settings.
- As built: `Colour` is an effect on a clip or a video/overlay track
  (`vodsmith_core::colour`); all five values are animatable parameters
  (`brightness`, `contrast`, `saturation`, `hue`, `gamma`; `gamma` exists, so it
  is included). The engine bin is `videobalance ! gamma`; both work in place
  and **keep the `GESFrameCompositionMeta`**, so no carry probe is needed:
  `tests/colour.rs` proves the zoom, an overlay above, fades and a Short's
  crop are unchanged under a colour effect. Inspector: a slider with Reset per
  value, "Reset colour", "Copy colour" and "Paste colour" (one `Batch`, one
  undo step; paste replaces the target's params and clears its keys), and a
  Colour menu on video/overlay track headers for the per-track effect.
- LUTs need `lut3d` or a frei0r equivalent, which is not installed. LUTs
  are a follow-up.

## Order
Presets (1) first: they are small and used every episode. Then the effects
foundation, which everything else from 2 to 11 builds on. Then ducking (2),
voice cleanup (3) and censor (4). Then the rest in the numbered order.
