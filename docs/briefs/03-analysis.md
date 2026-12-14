# 03 – Ingest and analysis brief

## Ingest
- Add recordings to a project via file picker, drag-and-drop or CLI.
- Probe every stream; identify audio tracks. Let me label tracks once
  (e.g. track 1 = mixed, 2 = mic, 3 = game) and remember that mapping as a
  default for future projects.
- Optional: attach game log files and pick the character/parser.

## Background jobs (in this order of priority)
1. Proxies (needed for smooth editing).
2. Waveform peaks for each audio track.
3. Mic transcript with word timestamps (whisper.cpp, CUDA, model selectable;
   default a medium English model).
4. Silence ranges on the mic track and low-activity ranges on game audio.
5. Game log events.
6. Scene/activity detection (video frame difference).

Each job: progress shown in the Analysis panel, cancellable, cached by asset
content hash, re-runnable with new settings.

## Game log events
- `LogParser` trait: `parse(lines) -> Vec<GameEvent>` with
  `kind` (Fight start/end, Death, LevelUp, Loot, Zone, Custom), timestamp,
  label, raw line.
- EverQuest parser first (possibly reusing my existing EQ log parser code).
- Map log timestamps onto recording time using an offset; show the offset in
  the UI with a nudge control, and let me align by clicking a known event.
- Merge nearby combat lines into one Fight span.

## Dead-air detection (drives suggested cuts)
Score each time window from: mic silence, low game audio activity, low
visual activity, absence of game events, and loading-screen detection
(very low scene variance). Produce `SuggestedCut` ranges with a reason and
a confidence. Thresholds and minimum cut length are configurable.
Suggestions are never applied automatically.

## Outputs exposed to the agent
Transcript, events, silence and suggested cuts must all be queryable through
the API (brief 05) in compact summaries, not raw dumps.
