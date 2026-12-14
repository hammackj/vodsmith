# 0006 The credit roll's window: pre-rendered frames, not a live mask

Status: accepted (brief 13 §3). Measured 2026-10-27 on an RTX 3080 Ti with
GStreamer 1.28.

The outro's member list scrolls up through a band fixed on screen, with
110 px linear alpha ramps at its top and bottom (1080p units). Kdenlive does
this with a luma mask (the shape filter) over the scrolling title, and
re-rasterises the vector title and the mask at 4K for every frame (about
6.5 minutes per 30 s render).

## Options looked at

1. **An effect on the roll's image clip** (`frei0r-filter-alphaspot`, as the
   censor uses). An effect works in the clip's own frame, which is the tall
   picture that moves; the band would have to be keyed against the scroll.
   Worse, a `GESEffect` on a clip makes GES ignore the clip's compositor pad
   settings (`posx`, `posy`, ...; see `censor.rs`), and those carry the
   scroll. It would need the censor's effect-clip and meta-carrying
   machinery on the overlay layer, plus a working size for a 3840x5221
   source, and alphaspot's edge is not the brief's linear 110 px ramp.
2. **A mask over the composited overlay layer.** The compositor has no
   mask or "destination-in" mode; masking only the roll's layer would need
   a nested timeline.
3. **Pre-rendered frames** (chosen). VODsmith draws the roll once (the text
   block renderer) and writes one RGBA PNG per frame of just the
   band: the rows of the roll that are in the window at that frame, with the
   ramps multiplied into alpha. The clip is an image overlay whose image is
   the numbered pattern `…/%05d.png`; the engine opens it as
   `imagesequence://…?framerate=<fps>` (`overlay::image_uri`).

## Measured

- `imagesequencesrc` + `pngdec` decodes 3840x1220 RGBA frames of dense
  test content at about 31 fps on one core (120 frames in 3.9 s). Text frames
  are mostly transparent and smaller.
- GES discovers the sequence (duration from the frame count), places it on
  an overlay layer like a picture, plays it frame by frame and keeps its
  alpha (engine test `an_image_sequence_overlay_plays_its_frames_with_alpha`:
  a block moving 4 px a frame is where frames 10 and 70 put it; its
  half-transparent part blends with the video).
- The `%` of the pattern must be escaped as `%25` in the URI; a bare `%05`
  is decoded as a control byte (`filename_to_uri` does the escaping).

## Consequences

- The scroll and the ramps are exact (computed per frame from the brief's
  formula), and the preview and the render show the same pixels.
- The frames are cached under `.vodsmith/roll/<hash>/`, named by everything
  that changes them (the block, window, size, frame rate and frame count),
  so a change makes a new folder and the engine reloads. A 30 s roll at
  4K60 is 1800 band-sized PNGs; mostly transparent, so a few hundred MB.
- The frames fit the clip's length when drawn. Trimming the clip does not
  re-time the scroll; "Update roll" draws it again for the new length.
- Drawing the frames takes time (one PNG encode per frame, spread over the
  cores), so the app does it off the UI thread with progress.
