# 07 – Export and YouTube outputs brief

## Main export
- Presets: 1080p60 H.264 (NVENC) and 1440p60 HEVC (NVENC), high-bitrate
  YouTube-friendly settings; custom preset editor.
- Renders from originals, never proxies. Background render with progress,
  cancel, and a notification when done.
- Loudness normalization to around -14 LUFS integrated as an option,
  with mic/game balance preserved.

## Companion outputs (written to `.vodsmith/exports/<name>/`)
- `chapters.txt`: YouTube chapter list from chapter markers (first at 0:00,
  minimum spacing respected). Agent can draft chapters from events and
  transcript.
- `description.md`: description draft with chapters, from project metadata.
- `thumbnails/`: candidate frames picked from high-activity moments and
  marked moments, as PNG.
- `transcript.srt`: optional captions from the mic transcript, remapped to
  the edited timeline.

## Shorts
- Select a range (or let the agent propose highlights), export 9:16 at
  1080×1920 with a crop window I can position and keyframe, optional
  burned-in captions from the transcript. Max 60 s by default; length is
  configurable.

## Out of scope (v1)
Uploading to YouTube directly.
