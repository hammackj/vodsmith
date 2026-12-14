# 13 – Member credit-roll outro

Written 2026-10-27: port a YouTube members outro previously built in
Kdenlive (by a generator script) to VODsmith. It needs text that VODsmith
could not draw yet: styled titles and a scrolling credit roll. Decisions:

- **Shape:** the outro is its own VODsmith project, one for the whole
  library (`<library>/outro/`), shared by every video ("a top level project
  that can be shared between videos"). It is rendered
  once (a month) to the shared outro file, which "Append outro to end of
  video" and new episodes use for any series that names no outro of its own
  (brief 12, series intro/outro). The roll is never rebuilt inside an episode. This is today's
  Kdenlive workflow: render standalone, append the file. (Outros later
  became library items of their own: several outros, each linked to games
  or series; see "Outros" in `docs/guide.md`.)
- **Members:** imported from YouTube's "Your members" CSV export, grouped
  and timed by VODsmith as the Kdenlive generator did.

The reference is the October 2026 Kdenlive build. Sizes are in **1080p design units** (×2 at 4K) and scale with
the output height, so the design scales rather than stretches.

## 1. The outro as it is now
30.000 s, 3840x2160 at 60 fps. Tracks, bottom to top:

| Track | Content |
|---|---|
| V1 footage | an outro gameplay take (in 5.083 s, 30 s), muted |
| V2 credit roll | the member list scrolling up, seen only through a band |
| V3 thank-you | "Thank You\nFor Watching!", static, fades in |
| A1 music | a royalty-free music track, gain -26.02 dB (5 %), no fades |

No fade-out, no logos. The game audio of the footage is not in the mix.

## 2. Styled text
Every text item: **TikTok Sans** (a variable font; weights 400 and 700),
white unless stated, horizontally centred on the frame, a **2 px outline**
of black at alpha 190, and a **drop shadow** black at ~78 % alpha (#c8),
blur 14, offset (3, 4).

- VODsmith's titles were `textoverlay` (three presets, a size). The
  thumbnail renderer (`thumbrender`, brief 11) already draws text with an
  outline and a blurred offset shadow using `ab_glyph`. Styled text extends
  that into a reusable **text block** renderer: font file or family, weight,
  size, colour, letter-spacing, line step, centre alignment, outline
  (width, colour with alpha) and shadow (colour with alpha, blur, offset),
  in **runs**, so one block holds lines of different styles.
- A styled title is drawn once to a transparent PNG (cached by content
  hash under `.vodsmith/`) and shown as an image overlay (brief 12 §7), so the
  engine composites a picture instead of laying out text every frame. That
  is the main reason the Kdenlive version takes ~6.5 min per 30 s: it
  re-rasterises ~40 vector titles and the mask at 4K for every frame.
- Fades are the clip fades overlays already have. The thank-you fades in
  over 1.25 s (75 frames) from transparent.

## 3. The credit roll
One tall block, top to bottom:

| Item | Style | Spacing |
|---|---|---|
| Heading `THANK YOU TO OUR MEMBERS` | 42 bold, gold rgb(242,193,78), tracking 4 | then advance 42×1.3 + 70 |
| Tier header `—  MEMBER  —` (em dash, two spaces, tier in capitals) | 34 bold, gold, tracking 6 | 56 before every tier but the first; advance 34×1.3 + 34 |
| Names | 44 regular, white | line step 66 |
| Bottom padding | | 30 |

Optional dated section header (unused now): 46 bold gold, tracking 5,
`—  LABEL  —`, 80 before and 44 after. Tier headers use a single em dash
each side: tracking applies after every character, so a doubled dash shows
a gap.

**Scroll:** straight up, exactly linear, no easing, over the clip. With
the roll `H` tall and the window `WIN_TOP..WIN_BOT`, the roll's top is at
screen `WIN_BOT` on the first frame and its bottom reaches `WIN_TOP` on the
last: `screen_y = scene_y - v(f)`, `v(f) = -WIN_BOT + (H - WIN_TOP + WIN_BOT) · f / (frames - 1)`.
The speed follows from the member count, so the roll always fills the clip
(example: 34 names, 5221 px tall at 4K, 6441 px in 30 s, about 215 px/s,
5.7 s per name). Past about 80 names the user raises the duration rather
than shrinking the type; VODsmith warns when a name would be visible for
less than 4 s.

**Window:** the roll is visible only in the band y 40–650 (1080p units)
with 110 px linear alpha ramps at both edges (fully opaque 150–540), so it
never meets the thank-you text. The band is fixed on screen while the roll
moves. In Kdenlive it is a luma mask with the shape filter.

Engine: the roll is a tall PNG on an overlay track with two position keys
(the scroll is linear, so two keys are exact). The band is the open
engine question: `frei0r-filter-alphaspot` (used by the censor, brief 12 §4)
draws a soft-edged rectangle into alpha, but an effect on the image clip
works in the image's own frame, which moves. Decision 0006 measures the options
(an effect clip on the overlay layer as the censor does on video, or a
mask element after placement) before building one.

## 4. Members from YouTube's CSV
Columns of the "Your members" export: Member, Link to profile, Current
level, Total time on level (months), Total time as member (months), Last
update, Last update timestamp, Price version timestamp, Price.

- Used: **Member** (the name), **Current level** (the tier) and **Price**
  (`$4.99`, orders the tiers).
- Tiers by price, highest first; names alphabetical within a tier,
  case-insensitive. Fullwidth and curly quotes become ASCII (`＇` → `'`).
- A snapshot: whoever is in the export, at the tier they hold in it.
  Lapsed members are not carried over and never get an "alumni" label. No
  date header by default.
- The CSV is copied into the series (`assets/members/`), so a later rebuild
  does not depend on `~/Downloads`. "Update members…" takes a new export
  and regenerates the roll in place: footage, music and every other edit in
  the outro project stay as they are. (Kdenlive's `--new-project` wiped a
  hand-made timeline once; VODsmith never rebuilds the project.)
- Several labelled snapshots stay possible (newest first; a member is
  credited in the first section they appear in) but are not in the UI.

## 5. The outro project and the shared outro
- **Outro project** (library page): the library's outro project
  (`<library>/outro/`) with the four tracks of section 1, made on first use.
  It asks for the members export when none is kept yet, so it always starts
  with its roll; the exports it used are kept in its `members/`. The footage
  slot starts empty (black) until a take is added; the music track starts at
  -26 dB. It is 3840x2160 at 60 fps.
- **Render and use as the outro:** renders it (x264 CRF 15, the
  2160p60-h264-crf15 preset, at its size) and makes the render the shared
  outro, `<library>/outro/outro.mp4`. Append outro and new episodes use it
  for every series that names no outro of its own; a series that does keeps
  it. An optional copy to a masters folder (for example
  `/path/to/Rendered Outros/`) is a setting, never the only output. An
  intra-frame master (DNxHR HQ 4:2:2 + PCM, as rendered from Kdenlive) is a
  follow-up: VODsmith makes
  its own editing copy of every clip, so scrubbing does not depend on it.
- CLI/MCP: `vodsmith outro new|members|status|render` (on the library's outro
  project unless `-p` names another) and the MCP tools
  `credit_roll_from_members` and `credit_roll_status`, so the agent can do
  the monthly refresh.

## Not in scope
Animated text other than the scroll, per-name effects, a text editor with
inline styling (runs are set by the roll generator and the title form),
nesting the outro project live in episodes.
