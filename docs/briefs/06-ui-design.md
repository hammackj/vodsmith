# 06 – UI design brief

Reference mockup: the "Gameplay Editor Mockup" canvas (main editor screen).

## Look
Dark, calm, tool-like. Content (gameplay frame, waveforms, events) carries
the color; chrome stays neutral. No gradients, glows or heavy shadows.
Custom-drawn timeline is the visual centerpiece.

## Tokens
| Token        | Value     | Use |
|--------------|-----------|-----|
| bg           | `#0E1014` | app background, preview surround |
| surface      | `#161920` | side panels, track lanes |
| surface-2    | `#1C2029` | cards, list items, inputs |
| surface-3    | `#262B35` | selected rows, active tabs, progress tracks |
| header       | `#12151B` | top bar, timeline area |
| border       | `#2A303C` | 1 px dividers and outlines |
| text         | `#E7E9EE` | primary text |
| text-muted   | `#A3ABB9` | labels, secondary text (passes 4.5:1 on surfaces) |
| accent       | `#5B9DFF` | selection, primary buttons, focus |
| playhead     | `#FF9A4A` | playhead, current transcript line, suggested cuts |
| clip-video   | `#2B4C8C` fill, `#5B9DFF` border | video clips |
| wave-mic     | `#2FB5A3` | mic waveform |
| wave-game    | `#9C7BFF` | game audio waveform |
| ev-fight     | `#FF9A4A` | fight spans |
| ev-level     | `#E8C547` | level-up |
| ev-loot      | `#4FD18B` | loot; also "done" status |
| ev-death     | `#F25C6B` | death |

Event kinds must also differ by shape or label (span vs tick, tooltip
text), never by color alone.

## Typography
- UI: Inter (bundled), 13 px base, 11 px for labels and uppercase section
  headers (0.8 px letter spacing), 600 weight for headings and primary buttons.
- Timecodes and numbers: JetBrains Mono (bundled), tabular.

## Shape and spacing
- Radius: 6 px small controls and lanes, 8 px buttons and cards, 10 px preview.
- Spacing scale: 4, 6, 8, 10, 12, 16 px. Panel padding 12–16 px.
- Buttons 32 px high (36 px for primary actions in the agent panel),
  icon buttons 36 px, play button 44 px circle.

## Layout (1440 × 900 reference)
- Top bar (48 px): app mark, project name, save state, agent connection pill,
  Shorts and Export buttons.
- Left panel (260 px): tabs Media / Library / Logs; recordings list with
  thumbnail, name, duration, codec, track count; Analysis job statuses with
  progress bars.
- Center: preview (16:9, letterboxed), overlay badges (proxy indicator,
  current game event); below it timecode, transport (prev event, play, next
  event), Split and Ripple delete.
- Right panel (340 px): Agent rough-cut card (summary, before/after
  runtime, Accept / Review cuts) above the Transcript (timestamped lines,
  current line highlighted in surface-3 with playhead-colored time, cut
  lines struck through at reduced opacity, "Follow playhead" toggle).
- Bottom timeline (~280 px, resizable): legend + zoom; 120 px track header
  column; ruler; Game log lane; V1; A1 Mic; A2 Game audio. Suggested cuts are
  hatched orange diagonal stripes with a dashed orange border between clips.
  Playhead is a 2 px playhead-colored line with a square handle on the ruler.
- All panels resizable and collapsible; layout persisted per user.

## egui implementation notes
- Set a custom `egui::Visuals` from the tokens; bundle fonts via `FontDefinitions`.
- Draw the timeline entirely with `Painter` (rects, paths, text); handle
  hit-testing manually. Virtualize: only draw what's visible.
- Waveforms from cached peaks, drawn as mirrored polylines/bars at the
  current zoom level.
- Keep 60 fps while scrubbing: no allocations per frame in the timeline
  draw path; cache text layouts (galleys) for clip labels.
