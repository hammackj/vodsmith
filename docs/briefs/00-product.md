# 00 – Product brief

## Problem
I post a YouTube video every day, almost all gameplay (EverQuest, EverQuest
Legends, WoW, FF14 and others). Most editing time goes into finding and cutting
dead time: loading screens, long runs, meditating/resting, AFK breaks, and
filler talk. General-purpose editors (Kdenlive today) don't know anything
about the game or what I said, so I scrub hours of footage by hand.

## Goal
Cut editing time per episode drastically by letting the app and an AI agent
do the rough cut, while I review and finish in the same app.

## Current pipeline (inputs the app must accept)
- Captured in OBS with NVENC HEVC, multiple audio tracks (mic separate from
  game audio).
- Transcoded to DNxHR HQ `.mov` via ffmpeg before editing.
- Game log files (e.g. EverQuest `eqlog_<Character>_<server>.txt`) with
  timestamped lines covering combat, deaths, level-ups and loot.

## Core workflow
1. Create a project from one or more recordings (plus optional game logs).
2. The app analyzes in the background: proxies, waveforms, mic transcript,
   silence ranges, scene changes, game log events.
3. I (or the agent) generate a rough cut: suggested cuts are shown on the
   timeline, not applied silently.
4. I review: accept/reject cuts individually or in bulk, trim, split, reorder.
5. Add titles/overlays as needed.
6. Export the main video, YouTube chapters, description draft, thumbnail
   candidate frames, and optionally Shorts.

## Users
Just me, on my own Linux machines. No accounts, no cloud, no collaboration
beyond the agent.

## Must-haves (v1)
- Multitrack timeline: video, mic audio, game audio, overlays.
- Smooth preview playback and scrubbing via proxies.
- Analysis features listed above, visible in the UI.
- Agent can read the project and propose or apply edits via MCP and CLI;
  every agent edit is undoable and marked as agent-authored.
- Export with NVENC to YouTube-ready H.264/HEVC.

## Non-goals (v1)
- Color grading, advanced effects, keyframed compositing beyond basics.
- Windows/macOS support.
- Multi-user collaboration or cloud sync.
- Plugin system.

## Success measures
- A typical 90-minute session becomes a reviewed, exported ~45-minute
  episode in under 30 minutes of my time.
- Scrubbing a 90-minute timeline feels instant (see engine spike criteria).
