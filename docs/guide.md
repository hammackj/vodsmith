# VODsmith user guide

VODsmith is a Linux desktop video editor for gameplay YouTube videos. One
program, `vodsmith`, does three jobs:

- **no arguments**: opens the editor (egui window);
- **subcommands** (`vodsmith status`, `vodsmith cut ...`): a CLI over the same project;
- **`vodsmith mcp`** and a local HTTP API: lets an AI agent (Claude Code) edit
  the project you have open, live.

This guide was written from the code, not from the design briefs. Where I could
not confirm a behaviour from the code it says so.

Contents: [1 Install](#1-install-and-build) | [2 First project](#2-first-project)
| [3 Editor tour](#3-editor-tour) | [4 Analysis](#4-analysis) | [5 Export](#5-export)
| [6 AI agent](#6-ai-agent) | [7 CLI reference](#7-cli-reference)
| [8 Limitations and files](#8-known-limitations-and-where-things-live)

---

## 1. Install and build

CachyOS / Arch packages:

```sh
sudo pacman -S gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad \
  gst-plugins-ugly gst-libav gst-editing-services frei0r-plugins ffmpeg
sudo pacman -S cmake     # only for transcription builds (compiles whisper.cpp)
sudo pacman -S cuda      # only for the GPU transcription build
```

- `gst-editing-services` (GES) is required for preview and render.
- `ffmpeg` is used for the AAC audio of exports.
- NVENC export needs the NVIDIA driver's `libnvidia-encode` / `libnvcuvid`
  (`nvcodec` in `gst-plugins-bad`). Without NVENC the export falls back to
  x264/x265 on the CPU (encoder policy `auto`).
  Driver workaround: some NVIDIA drivers crash the process when several NVENC
  sessions run at once in it, so VODsmith opens at most 2 at a time (1 of them
  for proxy encodes). Set `VODSMITH_NVENC_SESSIONS` (and
  `VODSMITH_NVENC_PROXY_SESSIONS`) to change that if your driver allows more,
  or to 1 if even two crash.
- `notify-send` (libnotify) is optional; it gives a desktop notification when an
  export ends.

Build:

```sh
cargo build --release                       # no transcription
cargo build --release --features transcribe # whisper on the CPU (needs cmake)
# whisper on the GPU (needs cmake + cuda); 86 = your GPU's compute capability
CMAKE_CUDA_ARCHITECTURES="86" cargo build --release --features transcribe-cuda
# EverQuest log import (fetches the Norrlog parser on the first build)
cargo build --release --features eq-logs
```

Features combine: `--features transcribe-cuda,eq-logs`.

`CMAKE_CUDA_ARCHITECTURES` is the compute capability of your GPU(s) without
the dot (`nvidia-smi --query-gpu=compute_cap --format=csv`; `8.6` → `86`,
several separated by `;`).

If nvcc rejects the system gcc as too new, set `CMAKE_CUDA_HOST_COMPILER`
(for example `gcc14`). The binary is `target/release/vodsmith`; put it on your
`PATH` or use the full path below.

Transcription is **off by default**. Without the feature the editor still shows
any transcript already in the project cache, and the empty Transcript panel says
"Transcription not built in". Details: `docs/decisions/0004-whisper.md`.

Download a whisper model once (resumable, SHA-256 checked) into
`~/.local/share/vodsmith/models` (or `$VODSMITH_MODELS_DIR`):

```sh
vodsmith models list
vodsmith models download medium.en        # default; small.en is the CPU fallback
```

Models: `tiny.en`, `small.en`, `medium.en` (default), `large-v3-turbo`.
Transcription runs in English (`en`) only.

### Updates

Only the AppImage (see "Install (AppImage)" in the README) updates itself.
While the editor is open it asks GitHub for the newest release 10 seconds
after it starts and then once a day. A newer release is downloaded in the
background next to the AppImage, checked against its `.sha256` and put in
place of the old file. It stays on the flavor you run: the CUDA AppImage
(`VODsmith-<ver>-x86_64-cuda.AppImage`, GPU transcription) updates to the
next CUDA one, the plain one to the next plain one. The top bar then says "VODsmith 0.2.0 is ready:" with
**Restart** and a link to the release notes. Restart quits the same way
Ctrl+Q does: if jobs, an export or an upload are still running it asks first.
Then it starts the new version with the same arguments. If you don't restart,
the new version runs the next time you start VODsmith.

- Turn it off in File > Settings… > Updates ("Check for and install updates
  automatically"). The setting is `updates.auto` in `settings.json`. In any
  other build the row is greyed out: updates come from your build or package
  manager.
- `vodsmith update` installs the newest release from a terminal, and
  `vodsmith update --check` only reports whether there is one (both take
  `--json`). Outside the AppImage they say so and do nothing.
- The AppImage's folder must be writable (`~/Applications` is). If it isn't,
  the top bar shows "Update failed"; hover over it for the reason, click it to
  dismiss. Failures are logged as well (`RUST_LOG=vodsmith=info`).

## 2. First project

### Create and open

```sh
vodsmith new ~/videos/my-first-video                 # 2560x1440 @ 60 fps by default
vodsmith new ~/videos/other --fps 30000/1001 --size 1920x1080
vodsmith -p ~/videos/my-first-video                  # opens the editor on it
```

A project is a folder. `vodsmith new` creates `project.vodsmith.json` (the source
of truth) and a `.vodsmith/` working folder, and four default tracks:
**V1 Gameplay** (video), **O1 Overlay** (titles), **A1 Mic** and **A2 Game**
(audio).

Inside the editor you can instead start with no project: the start screen has
**New project** and **Open project** (both open a folder picker) and a Recent
list (last 8). The same items are in the **File** menu: *New project...*,
*Open project...*, *Recent projects*. Opening a project closes the current one.
Only one process can have a project open for writing at a time (a lock in
`.vodsmith/lock`).

On the library page, a series card whose episodes are not all on YouTube yet
(no uploaded or linked video) shows a pencil pill on its cover's top left
with how many: "2 drafts". An episode or video in the render queue shows a
clock pill on its cover's bottom right: "Queued #2" (its place among the
waiting ones) or "Rendering". It is read with the library's rescan, every
few seconds.

**Release date and summary**: the Episode panel has **Release date**
(`YYYY-MM-DD` or `YYYY-MM-DD HH:MM`) and **Summary** (a few sentences on what
happens; the agent can write it from the transcript with `set_summary`).
Both are undoable and, with the optional Nox board sync, go on the
video's Nox card: the release date as its due date.

**Written guide link**: the Episode panel's **Written guide link** takes the
full address of the video's written guide (e.g. a page on your own site). The
description then gets a `Written guide: <link>` line after its own text, above
the default description, in `description.md` and in what `vodsmith youtube
upload` and `update` send. It is left out when the description already has the
link. The agent sets it with `set_guide_url`, the CLI with `vodsmith episode
--guide-url URL` (empty clears it). Only `http://` and `https://` addresses
are accepted; it is undoable.

**Title ideas**: the agent can offer three to five titles from the
transcript (`suggest_titles`, or `vodsmith episode -p DIR --title-idea "…"`
repeated, best first, for an episode that is not open; `--clear-title-ideas`
removes them). They show as buttons under **Episode title** in
the Episode panel, and on the series page under **Title ideas**, one row per
episode that has some, so you can name a batch of new episodes without
opening each. Clicking one makes it the episode title (the title follows the
series' pattern); the one in use is highlighted, and **Dismiss** clears an
episode's ideas. From the series page an episode that is not open is edited
in place (one undo step in its history); one open in another program (say
the agent's `vodsmith mcp`) cannot be changed until it is closed.

**Standalone videos**: a video in no series (no episode number, intro or
outro), opened like a plain editor project. On the library page,
**Videos** > **New video…** asks for a name, makes
`<library>/videos/<id>/` (the id comes from the name: "Raid Night" is
`raid-night`) and opens the editor on it, titled with the name. Its card
opens it again; right-click for **Add to render queue** or **Move to trash**
(`<library>/.trash/videos/`). Exports are named after the id. The agent has
`list_videos` and `create_video` (`name`, `recordings`, `roles`), which
also starts its editing copies in the background.

Everything saves itself: every edit is written to disk when it happens. The top
bar shows **Saved**, or **Not saved: <reason>** if writing failed.

### Import recordings

Any of these (the project must be open first; dropping files with no project
open just shows a toast):

- **Media** tab (left panel) > **Add recordings...** (file picker, video
  extensions mkv, mp4, mov, webm, avi, m4v, ts, flv);
- drag files from your file manager onto the window;
- double-click a recording in the Media list, or right-click > **Append to
  timeline**, to add it again at the end;
- CLI: `vodsmith add FILE...` (see section 7).

**What gets placed.** Each recording is appended at the end of the timeline as
one undo step:

- one video clip on V1;
- one audio clip per audio stream whose role is not `Unused`, **each on its own
  track**, all linked to the video clip (they select, move and split together).

Tracks are created as needed, in this order from top to bottom: **Mic, Game,
Music, Other, Mix**. The default A1 Mic and A2 Game tracks are reused for Mic
and Game streams. An `Other` stream gets a track named after the stream's title
(for example "Discord"); a second stream of the same role gets "Game 2" etc.
The **Mix** track (OBS's combined track) is created **muted**, because it
repeats the other streams; unmute it in its track header if you want it. (If
Mix is the only audio stream it is not muted.) A toast tells you when a track
was created muted.

**The role dialog.** If the file has audio and VODsmith has not seen it before,
an "Audio tracks" dialog asks what each stream is: Mix, Mic (voice), Game,
Music, Other or Unused. The suggestion comes from:

1. the roles you chose last time for the same stream layout (remembered in
   `~/.config/vodsmith/track-roles.json`, keyed by the ordered stream titles, or
   by stream count when titles are missing);
2. otherwise a title heuristic: "mic"/"voice" > Mic, "game" > Game, "music" >
   Music, "mix" > Mix, "discord" > Other; untitled or unmatched streams become
   Unused. If no title matches anything, stream 1 is Mix and the rest Unused.

Buttons: **Add to timeline** (tick "Remember for this layout" to save the
choice) and **Skip** (adds nothing). Several files queue: one dialog at a time.
A file already in the project, or without audio, skips the dialog and reuses its
roles.

Recordings added before every stream got its own track: Media tab >
right-click the recording > **Add all audio streams** (or
`vodsmith add-streams`). One undo step; new clips are linked to the video.

After placing, background jobs run (progress in the **Analysis** tab's
**Jobs** list, with per-job Cancel and *Clear finished*): a **proxy** (960x540 all-intra
MJPEG plus a WAV per audio stream) and **waveforms**; with a transcription build
also a **transcript** of the Mic stream. The preview shows "Loading preview"
until the proxy exists, then reloads by itself.

## 3. Editor tour

### Layout

```
+-----------------------------------------------------------------+
| VODsmith  File Edit   project name  Saved      Agent pill Export |  top bar
+-----------+----------------------------------+------------------+
| Media     |                                  | AGENT ACTIVITY   |
| Library   |   Preview (16:9)                 | Agent rough cut  |
| Logs      |   timecode, transport            |                  |
|           |                                  | Transcript       |
+-----------+----------------------------------+------------------+
| Timeline: ruler, tracks, game log lane                          |
+-----------------------------------------------------------------+
```

- **Top bar**: File and Edit menus, project name and save state, the agent
  connection pill, **Export** (turns into a progress bar and Cancel while a
  render runs). **Shorts** opens the Shorts panel.
- **Left panel**: tabs **Media** (recordings, jobs), **Library** ("Coming
  later"), **Logs** (game logs). Panels are resizable by dragging their edges.
- **Preview**: letterboxed 16:9 frame, `position / duration` timecode
  (HH:MM:SS:FF), badges: `PROXY` (the preview always plays the 960x540 proxy;
  export uses the originals), the shuttle speed (e.g. `4x`) while playing, and
  the game event at the playhead. Buttons under it: **Prev event**, play/pause,
  **Next event** (the two need a game log), **Split**, **Ripple delete**.
- **Level meter**, right of the preview: the mix you hear while playing, left
  and right, -60 to 0 dBFS. The solid bar is the RMS (loudness), the dim bar
  over it the peak; green up to -18, yellow to -6, red above. The white line
  holds the recent peak. The light at the top turns red when a peak reaches
  full scale (clipping) and stays on for 3 s; click the meter to clear it. It
  measures the preview mix only and is not part of an export.
- **Right panel**: Agent activity, Agent rough cut, Transcript.
- **Switching episodes with jobs running** does not ask: the jobs
  stop there, are saved, and go on in the background once the episode is
  closed (**Tasks > Background**). Opening that episode again takes them
  back. The render queue keeps rendering when you leave an episode; only
  an Export of the open episode asks first, and quitting asks as before.
- **Tasks** (top bar, also on the library page): everything running in the
  background in one window. This project's jobs (editing copies,
  waveforms, transcripts, with Cancel, Retry and Pause), the agent's
  background work (episodes it prepares, outros it renders, with progress)
  and the render queue. The button shows the open project's jobs ("3 jobs ·
  42 %") and the agent's ("agent 2").
- **Agent pill**: "connected" whenever `vodsmith mcp` runs, on the library
  page too (it keeps a small file in `$XDG_RUNTIME_DIR/vodsmith/agents/`);
  inside an episode it also shows when the agent is working on it.
- **Toasts** in a corner report results and errors.

### Keyboard

Keys are ignored while a text field has focus. Holding Alt ignores everything
except Alt+I / Alt+O. Ctrl only matters for the bindings that list it.

**Transport**

| Key | Action |
|---|---|
| Space | Play / pause |
| L | Play forward; each further press steps the speed 1x, 2x, 4x, 8x (stays at 8x) |
| J | Same in reverse (at the very start it stays stopped) |
| K | Stop and reset speed to 1x |
| K held + J / K held + L | Step one frame back / forward |
| Left / Right | Step one frame back / forward (pauses; holding repeats) |
| Shift+Left / Shift+Right | Jump 1 second back / forward (clamped to the timeline) |
| Up / Down | Previous / next edit point (a clip start or end) |
| Home / End | Start / last frame of the timeline |
| Shift+Up / Shift+Down | Previous / next game log event |

**Editing**

| Key | Action |
|---|---|
| S | Split at the playhead: the selected clips, or every clip under the playhead if none selected |
| Delete or Backspace | Delete: the selected marker, else reject the selected suggested cuts, else lift the selected clips (leaves the gap), else ripple-delete the selected range |
| Shift+Delete / Shift+Backspace | Ripple delete: remove the selected clips or range and close the gap |
| Ctrl+D | Duplicate the selected clips |
| Ctrl+L | Link the selected clips (needs 2 or more) |
| Ctrl+Shift+L | Unlink the selected clips |
| M | Add a marker ("Marker") at the playhead |
| Shift+M | Add a chapter ("Chapter 1", "Chapter 2", ...) at the playhead |
| T | Add a 3 s title at the playhead on the first overlay track and open its editor |
| Enter or A | Accept the selected suggested cuts |
| R | Reject the selected suggested cuts |
| V | Keep the selected suggested cuts as the game's voice-over: nothing is cut, the Game track is boosted over them and the mic ducked under them |
| E | Trim dead ends: cut the silence before the first word and after the last; a learned sound (the ding) keeps its window like a word, so a ding in the quiet at either end stays (also the timeline's "Trim dead ends" button and Edit menu); hover the button to preview the two ranges |
| Ctrl+Z | Undo |
| Ctrl+Shift+Z or Ctrl+Y | Redo |

**Marks and view**

| Key | Action |
|---|---|
| I / O | Set the In / Out mark at the playhead |
| Alt+I / Alt+O | Clear the In / Out mark |
| X | Set In and Out around the clip under the playhead (selected clip first, else a video clip, else any) |
| N | Toggle snapping |
| Esc | Cancel a drag in progress; otherwise clear the selection |
| F3 | Timeline draw-time overlay (debug) |
| F12 | Preview statistics overlay (debug) |

In/Out marks are view state, not edits: they are not undoable, and are saved in
`.vodsmith/view.json`. Export can use them as its range.

The same edit operations are in the **Edit** menu (with the next undo/redo step
named, e.g. "Undo Split ...") and in the timeline right-click menu.

### Timeline mouse

| Gesture | Result |
|---|---|
| Click / drag on the ruler | Move the playhead (scrub); snaps if snapping is on |
| Click a clip | Select it and its linked partners; Shift+click adds to the selection |
| Drag a clip body | Move the selected clips (linked ones together). A single unlinked clip can also be dragged to another track of the same kind |
| Drag a clip edge | Trim that edge (linked clips follow); the preview shows the frame at the edge. Hold **Alt** for a ripple trim (the gap closes) |
| **Alt**-drag a clip's body | Slip: the clip (and its linked audio) stays where it is and its source slides under it, so it plays another part of the file; the clip shows the source range it would play (`source 5.08 s – 35.08 s`). Dragging left plays later footage. One undo step. Right-click > **Source start** types it instead (`5.083`, `5.083s`, `0:05.083`). CLI: `vodsmith slip c12 1s` |
| **Ctrl**-drag an audio clip's edge | J or L cut: only the audio of the recording's link group moves its edge, so it starts before (J) or ends after (L) the video; the audio next to it is trimmed underneath, and a `J` or `L` marks the cut. Drag back to the video's edge to undo. CLI: `vodsmith audio-cut c12 --lead 1s --tail 12f` |
| Hold **Shift** while dragging | Temporarily disable snapping |
| Esc during a drag | Cancel it, nothing is changed |
| Drag on empty lane space | Select a time range (marquee); click empty space to clear |
| Click a ruler marker / drag it | Select / move it. Double-click renames it |
| Click an event in the Game log lane | Select it and jump the playhead to it |
| Mouse wheel | Zoom around the pointer |
| Shift+wheel, or horizontal wheel | Scroll in time |
| Wheel over the track headers, or Alt+wheel | Scroll the tracks up/down (also a scrollbar at the right edge) |
| **Snap**, **-**, **+**, **Fit** buttons | Toggle snapping, zoom out/in, fit the whole timeline |
| Right-click | Context menu (see below) |

A drag is exactly one undo step. Snapping pulls to the playhead, markers, game
events and clip edges within 8 px (the playhead wins ties). A trim cannot go
past the source footage or make a clip shorter than one frame.

Context menus: on a clip: Split, Ripple delete, Lift, Duplicate, Link, Unlink
(plus **Audio...** on audio clips and **Edit title...** on titles). On empty
space: Split, Ripple delete, Add marker, Add chapter, Add title. Items that do
not apply are greyed out.

Time ranges, markers and the "range" selection: dragging on empty lane space
makes a range; Delete or Shift+Delete then ripple-deletes it on all tracks.

### Titles

Press **T** (or right-click empty space > Add title) for a text title on the
overlay track. The title editor opens next to it: text, placement (**Lower
third**, **Center**, **Top**) and font size. Reopen it by double-clicking the
title or right-click > **Edit title...**. Titles trim and move like clips.

### Styled text, the credit roll and the outro

**Edit > Text and outro** has the outro's tools:

- **Add text… / Edit text…**: a styled text overlay across the frame (font,
  bold, size, colour, outline, drop shadow, line gap, top as a % of the
  height, fade-in). It is drawn once to a PNG (`.vodsmith/text/`), so it costs
  nothing at playback. The defaults are the outro's "Thank You / For
  Watching!" (TikTok Sans bold).
- **Credit roll from members…**: pick YouTube's "Your members" CSV export
  (Studio > Earn > Memberships > Your members > Export). Members are grouped
  by tier (highest price first) and sorted by name; the export is kept in the
  series (`assets/members/`). The roll scrolls up through a band at the top
  of the frame with soft edges, and is timed to fill its clip. Its frames are
  drawn in the background (a few seconds at 4K) into `.vodsmith/roll/`. With a
  roll already in the project only that roll changes. A warning says when
  names go by in under 4 s: make the roll longer rather than the text smaller.
- **Render and use as the outro…** (in an outro's project): renders it with
  x264 CRF 15 at its size to the outro's `renders/outro-<date>.mp4` and makes
  that its current render (`outro.mp4`); optionally also copies it to a folder
  you name.
- **Append outro to end of video**: puts the series' outro after the last
  clip of the episode (one undo step).

### Outros

The library page has an **Outros** row under the series: one card per outro,
showing a frame from the middle of its current render, what it serves and when
it was rendered. Each outro is a folder, `<library>/outros/<id>/`, holding its
project, its footage and music, the members exports it used, every render
(`renders/`) and the current one (`outro.mp4`). Keep one per game if you like.

- **New outro…** asks for a name and the games it is for, then for YouTube's
  members export, so it starts with its credit roll. The project is 4K60:
  footage track, credit roll, the thank-you text fading in over 1.25 s, and the
  music track at -26 dB (the footage's game audio is muted). Cancelling the
  export picker makes nothing.
- To pick which 30 s of a long take the outro shows: Open in editor, then
  **Alt**-drag the footage clip (or right-click > **Source start**).
- Click a card for the outro's page: **Open in editor**, **Render…**,
  **Update members…** (opens the project and asks for a new export),
  **Used for** (a checkbox per game and per series), **Footage and music**
  (**Add…** copies files in; **Use as footage** / **Use as music** puts one
  on the project, cut to the outro's length, one undo step; the project must
  not be open in the editor), and **Remove outro…** (asks first; the folder
  goes to the library's `.trash/`).

**Which outro a series gets:** its own choice in the series window comes
first (an outro, or a plain video file); else an outro linked to it on the
outro's page; else an outro linked to its game (when two are, the most
recently linked wins). With none of these the series has no outro. An older single
library outro (`<library>/outro/`) becomes the outro `members` the first time
the library is scanned.

The monthly refresh: on the outro's page, *Update members…* with the new
export, then *Render…*. From the CLI: `vodsmith outro list`, `vodsmith outro new
<id> --name NAME [--game G]… [--series S]… [--csv FILE]`, `vodsmith outro
link|unlink <id> --game G | --series S`, `vodsmith outro members <id> <csv>`,
`vodsmith outro status <id>`, `vodsmith outro render <id> [--copy-to DIR]`. The
agent has `list_outros`, and `credit_roll_from_members` and
`credit_roll_status` on the open project (open the outro's project for them).

### Track headers

Each track has a header at the left of the timeline.

- Audio tracks show **M** (mute), **S** (solo) and a **dB** value: drag it, or
  click and type (range -60 to +12 dB; one undo step on release).
- Double-click a name to rename. Right-click: *Rename...*, *Select all clips
  on this track*, *Add <kind> track below*, *Remove track* (only for an empty
  track).
- **Edit > Unlink all clips** unlinks every linked clip of the project (one
  undo step); *Unlink clips* (Ctrl+Shift+L) only the selected ones.
- Video and overlay tracks have no M/S/gain controls in the editor.

### Clip audio: gain and fades

Double-click an audio clip (or right-click > **Audio...**) for a small popover
with the clip's **Gain** (dB) and **Fade in / Fade out** (timecode HH:MM:SS:FF,
or seconds like `0.5s`). Fades can also be dragged by the handles on the clip.
Each change is one undo step. Playback volume is track gain times clip gain.

### Undo and redo

Every change (yours, the CLI's, the agent's) is an edit with an author, and the
history is shared. Ctrl+Z / Ctrl+Shift+Z or the Edit menu. A recording import,
a drag, "Accept all" and an agent request with a group are each one step.

## 4. Analysis

### Proxies and waveforms

Built automatically after import (see section 2). Audio clips draw their
waveform once it exists. If something failed or you imported with
`vodsmith add --no-wait`, run `vodsmith proxies`. The **Jobs** list in the
**Analysis** tab (next to Media) shows every job (proxy, waveform, transcript, silence, events, scenes,
activity, dead air) with state, progress, ETA and Cancel; a result already in
the cache shows "cached". The **Jobs** chip in the top bar ("3 jobs · 42 %")
opens the same list in a window, with Pause queue, Run next, Retry and Dismiss.

Unfinished jobs are saved in `.vodsmith/jobs.json` and start again when the
project is reopened (finished work is cached and not redone; a proxy restarts
from the beginning). A cancelled job does not come back; a failed one stays,
with its error, until retried or dismissed. Renders are not saved. Quitting
(window close, Ctrl+Q) or closing the episode while jobs run asks first:
**Quit, resume later**, **Wait** (quits when the queue empties) or **Cancel**.
`vodsmith jobs` lists them (`cancel ID`, `retry ID`, and `resume` to run the
saved ones in the terminal when the editor is closed); `GET /v1/jobs` and the
MCP `jobs` tool do the same for the open editor.

### Silence, activity and dead air

These run when you generate a rough cut (below) or `vodsmith roughcut`, and are
cached in `.vodsmith/cache.db`. They look at: mic silence, game-audio level, low
visual change between frames, loading screens, missing game events and missing
speech. They only ever produce **suggestions**.

### Transcription (transcribe builds only)

With `--features transcribe[-cuda]` and a downloaded model, the editor
transcribes the **Mic** track of every recording you add, once its proxy audio
exists. For earlier recordings the empty Transcript panel has a **Transcribe**
button. The model is the one in Analysis settings (default `medium.en`), or
`VODSMITH_TRANSCRIBE_MODEL` if set; if it is not installed you get a toast naming
the `vodsmith models download` command. (README says "the best installed model";
the code uses the configured one, so download the one you pick.)

From a terminal, `vodsmith transcribe [ASSET...] [--model NAME] [--force]
[--no-wait] [--json]` does the same for all recordings (or the asset ids/paths
you name). The model order is `--model`, then `VODSMITH_TRANSCRIBE_MODEL`, then
Analysis settings. It builds missing proxy audio first, skips recordings already
transcribed with that model unless `--force`, shows percent per recording on
stderr, and prints words, audio length, model, time taken and speed (x
realtime) on stdout or in `--json`. With the project open in the editor the job
runs on the editor's queue (`POST /v1/transcribe`) and the Transcript panel
updates; `--no-wait` queues it and returns. Without a transcribe build it fails
with "transcription not built in; rebuild with --features transcribe or
transcribe-cuda"; a missing model points to `vodsmith models download <name>`.
The agent's `transcribe` tool does the same on the open episode; its
`add_recordings` and `create_episode` tools add recordings (section 6).

### Game logs (EverQuest, eq-logs builds only)

EverQuest and EverQuest Legends logs are behind the `eq-logs` cargo feature,
off by default (`cargo build --release --features eq-logs`). Without it the
Logs tab has no **Attach log...** button and `vodsmith logs` does not exist,
but a log already attached to a project keeps its cached events, lane and
offset controls.

The parser is [Norrlog](https://github.com/hammackj/norrlog)'s `norrlog-core`
library, a git dependency pinned to a commit; the first `eq-logs` build needs
network access to fetch it. One parser reads both games: a log attached as
`eq` is read as EverQuest, `eql` as EverQuest Legends (which adds the boss
difficulty tier, from the zone name, to boss kills).

Left panel > **Logs** tab > **Attach log...** (file filter `.txt`, `.log`), for
example `eqlog_Name_server.txt`. It attaches to every recording with video and
parses with the `eq` parser; the character name comes from the file name.
Events (fights, deaths, level-ups, loot, zone changes) appear in a **Game log**
lane on the timeline, as a badge in the preview, in `vodsmith events`, and as
snap targets. **Shift+Up/Down** or the Prev/Next event buttons jump between
them.

`vodsmith logs find` / `attach` look for logs in each game's log folder:
`vodsmith logs folder [eq|eql] [--set DIR]` shows or sets it. Unset, it
is the game's `Logs` folder in the standard Wine prefix (`$WINEPREFIX`, else
`~/.wine`, under `drive_c/users/Public/Daybreak Game Company/Installed Games/`);
CrossOver, Lutris or Proton installs set the folder instead.

Log lines only have wall-clock times, so VODsmith estimates when each recording
started, first match wins: the OBS file name timestamp
(`YYYY-MM-DD HH-MM-SS`), the container creation time, then file modification
time minus duration. The Logs tab shows which was used.

If events are early or late, fix the clock skew with the **Offset**:

1. Nudge with **-1 s / -100 ms / +100 ms / +1 s** (or **Reset**), or
2. **Align**: click an event in the Game log lane (or use Prev/Next event),
   scrub the preview to the moment it really happened, then press
   **Align here (+x)**.

Changing the offset only remaps cached events; it never re-parses the log.
**Detach log** removes it. Attach, offset and detach are undoable edits.

### Rough cut

Right panel > **Agent rough cut** card.

Two kinds of cut are proposed. **Dead air**: the mic silent, the game
quiet and the picture still at once (a loading screen, waiting around).
**No talking**: a stretch of at least a minute where you say nothing (the
mic silent and no transcript words), whatever the game does, e.g. sorting
bags in town with the music playing; its reason reads "no talking for 8 m
39 s" and its confidence is 0.60. Analysis settings > **Cut no talking
longer than** sets the length (0 turns it off).

1. **Generate rough cut**: analyses any missing signals, scores the footage and
   fills the card with suggested cuts (the progress text says which recording is
   being analysed). Nothing on the timeline changes yet. Pending cuts are drawn
   as orange hatched regions with a dashed border over the tracks they cover;
   hover one on the timeline for its reason and confidence.
2. The card shows the count, total seconds of dead air, and the runtime if all
   were accepted. Each row: timecode, length, confidence, reason; click it to
   select (Shift+click to add), **Accept** / **Voice-over** / **Reject** per
   row. **Voice-over** is for a quiet stretch where the game is talking (a
   quest NPC the voice-over transcript missed, often because of music under
   it): the footage stays, the Game track is boosted over it and the mic
   ducked under it (the boost and the duck are added if the tracks have
   none), and no rough cut lands on it again. Reject it later to take the
   boost off again; undo works too. The review bar has the same button.
3. Bulk buttons: **Accept all**, **Review cuts** (selects the first cut and
   moves the playhead to it), **Reject all**, **Accept in range** (cuts that
   touch the timeline range you dragged), and **Accept N at or above** with a
   confidence slider.
4. Keys with cuts selected: **Enter** or **A** accept, **V** keep as
   voice-over, **R** or **Delete/Backspace** reject.

**Rescan the edit** (beside Generate) looks at the timeline as it is cut now,
after you have accepted cuts or trimmed by hand:

- Quiet that the cuts brought together (the quiet end of one kept piece and the
  quiet start of the next) is scored as one stretch, so it can become dead air
  that neither piece was on its own. Such a cut comes as one suggestion per
  piece, its reason ending "(across a cut)"; accept them all.
- Mic pauses at least as long as **pauses ≥ N s** (default 2 s) are tightened
  to 0.3 s each side, whatever the game and picture do: the gaps between
  sentences in a patch-notes read that are far too short to be dead air.
  Their reason reads "pause 2.5 s", confidence 0.85.
- Clips at another speed, and recordings with no analysis (intro, outro), are
  never cut. Like Generate, it replaces your pending suggestions.

`vodsmith roughcut --edited --pauses 2` does the same from the command line.

Accepting ripple-deletes what the cut covers (one undo step). Rejected cuts are
remembered, not drawn. Cuts whose footage is no longer on the timeline are
"stale" and hidden.

**Settings...** opens the *Analysis settings* dialog (saved in
`.vodsmith/analysis.json`):

- Cuts: *Dead-air threshold* (0 to 1; CLI default 0.75) and *Minimum cut length*
  (seconds; default 8);
- Audio: for Mic and Game, "silent below" / "audible above" (dBFS) and "shortest
  silence" (s);
- Video: "Low activity below" frame-difference and "Shortest low activity" (s);
- Signal weights (collapsed): mic silent, game audio low, low visual change,
  loading screen, no game events, no speech;
- Transcription: whisper model.

Buttons: **Save and re-run** (also queues the analyses again; new parameters
make new cache entries, old ones stay), **Save**, **Defaults**, **Cancel**.

### Transcript panel and text editing

Right panel, below the cards. Lines follow the edited timeline: text you cut is
struck through or hidden.

- Click a word: move the playhead there. **Follow** (checkbox) keeps the current
  line in view while playing.
- Drag across words, or double-click a word, or Shift+click to extend: selects
  those words and the matching time range on the timeline.
- With words selected, **Delete / Backspace** ripple-deletes that speech (one
  undo step). Text editing is disabled while the search box is non-empty.
- **Search transcript** filters lines.

### Transcript keywords

Words and phrases you want to see on the timeline: boss names, "wipe",
catchphrases. **Keywords…** (top of the Transcript panel) opens the lists:
**All videos** (kept in `settings.json`) and the open episode's series
(kept with the series). Type a word or phrase and **Add to this series** or
**Add to all videos**; click a keyword (it shows how often it is said) to
remove it. Matching ignores case and punctuation, and a phrase matches word
by word ("oh no" finds "Oh, no!").

- **Keywords lane**: under the game log, a tag where each keyword is said
  (where tags crowd, the later ones are ticks). Hover for the words as said;
  click to move the playhead there. The lane appears when there are hits.
- **Suggest from the transcript**: names (capitalised mid-sentence, said at
  least twice) and words said unusually often; **Add** puts one on the
  series' list (the global one outside a series).
- **Chapters at keywords**: a chapter marker where each keyword is first
  said, at least a minute apart and from the chapters already there, named
  after the keyword (one undo step).
- **Shorts**: a keyword said counts as a hot moment for the shorts finder.

The agent has `list_keywords` and `set_keywords` (library tools),
`keyword_hits`, `suggest_keywords` and `keyword_chapters` (`every`,
`min_gap_secs`) on the open episode.

### Sounds (the level-up ding)

A sound the game makes, learned once and then found in every recording by
how it sounds (normalised cross-correlation of the 16 kHz audio, a few
seconds an hour of recording).

- **Learn it**: right-click the audio clip where it sounds (the game track
  for a ding, just before it starts) > **Learn sound here…**, name it
  (`ding`), give it a label for the timeline (`Ding!`) and a length (0.2 to
  5 s, 1.5 s by default), **Learn**. It is learned from the clip's own track
  and from where the sound starts, found within a second of the click, and
  listened for in that kind of audio (game, mic, ...) of every recording.
  From the command line: `vodsmith sounds learn ding -p DIR --at 52:54
  --label "Ding!"` (`--length`, `--role game`, `--exact` to use `--at` as
  it is). Learning the name again replaces the clip. The sounds are yours, not the project's:
  `~/.config/vodsmith/sounds.json` and a 16 kHz WAV per sound in `sounds/`.
- **On the timeline**: each place it sounds is a tag on the Keywords lane
  with the sound's label; hover for how well it matched. The editor listens
  for new sounds in the open episode's recordings by itself (on opening, then
  every half minute), and **Generate rough cut** and **Detect silence** do
  too. `vodsmith sounds find -p DIR` lists them in timeline time.
- **In the rough cut**: a dead-air cut never takes a sound out. The cut goes
  around it, leaving `keep_before` (3 s) before it starts and `keep_after`
  (3 s) after, so a long quiet stretch with a few dings becomes ding, ding,
  ding between the talking. Pieces under a second are not cut; the split
  cuts' reason says "(around a sound)". Tune with
  `vodsmith sounds edit ding --before 1 --after 3 --threshold 0.6` (a match
  is 0 to 1; a real ding scores 0.75 and up, the default threshold is 0.6).
- `vodsmith sounds list`, `vodsmith sounds remove ID`.

### Voice-over (the game talking)

Quest dialogue and NPCs talking while you are quiet. Whisper transcribes the
**Game** track on its own, into a voice-over transcript kept apart from the
mic's (captions, shorts and keywords still only hear you). A line of it
counts as voice-over when it reads like speech (two or more real words,
whisper fairly sure of them, not one of the phrases it writes over music)
and the mic is quiet there (0.3 s clear of your words).

- **Boost it**: Game track header menu > **Boost the voice-over**. The
  track goes up 6 dB (0 to 12 dB, with attack, hold and release like a duck)
  while the game speaks and stays as it was everywhere else; the line on the
  Game lane shows the envelope. Adding it transcribes the game audio of
  every recording that has none yet (a GPU job in the jobs panel), and it
  follows cuts and new transcripts by itself. **Bake to keyframes** turns it
  into a Gain with editable keys. From the command line:
  `vodsmith voiceover boost -p DIR --db 6` (`--track` for another track).
- **Read it**: the Transcript panel's **Voice-over** switch shows the game's
  lines on the timeline (search, follow, and select words to cut work the
  same); **Find voice-over** transcribes it. `vodsmith voiceover find -p DIR`
  transcribes and lists it, `vodsmith voiceover list` lists what is cached.
- **In the rough cut**: once a recording's voice-over is transcribed it
  counts as talking, so "no talking for N minutes" cuts stop at it.
- **Voice-over first** (the check box beside **Generate rough cut**, also in
  Settings, saved per project): the rough cut also transcribes the Game
  audio and puts the game's lines in front of you, in the same undo step as
  the cuts. The Game track gets a boost over *every* line (also where you
  talk over it; the boost's **Also while I talk**), and the Mic track gets
  **Duck under the voice-over** (-12 dB while the game speaks, also offered
  in the Mic track's header menu). Running it again changes nothing that is
  already there. `vodsmith roughcut --voice-over` does the same, and
  `vodsmith voiceover boost --first` adds only the boost and the duck.

## 5. Export

Click **Export** in the top bar (needs a project with clips; only one render at
a time).

| Setting | Meaning |
|---|---|
| Preset | `1080p60-h264` (12 Mbit/s), `1440p60-hevc` (24), `1440p60-h264` (24), `2160p60-h264-crf15` (4K, x264 constant quality CRF 15, CPU), `2160p60-hevc-cq` (4K, NVENC HEVC constant quality CQ 16 at its best settings, GPU), plus your own. The timeline is scaled to the preset size; the frame rate is the project's |
| Video bitrate | kbit/s, starts at the preset's value; a constant-quality preset shows its quality instead |
| File name | No slashes; `.mp4` is added |
| Range | **Whole timeline**, **Marked In / Out** (appears when both marks are set; the I/O keys), or **Typed** timecodes (e.g. `0:10`, `90s`, `00:01:30:00`) |
| Captions | Writes `<name>.srt` from the transcripts, mapped onto the edited timeline |
| Thumbnails | Writes 12 PNG candidates: "thumb" markers, the first and last frame of the footage (intro and outro left out; a black or blurry one steps inward up to 10 s), then the busiest moments. In a series with a thumbnail layout each one also gets `<name>-layout.jpg` beside it with the layout applied (logo, episode number, title), and `-layout.png` when that fits in 2 MB |
| Loudness | "Normalize to" a LUFS target (-30 to -5, default -14): one master gain, with a limiter if needed |
| Save preset | Stores the current size/codec/bitrate under a new name in `~/.config/vodsmith/presets.json` (built-in names are refused) |

The dialog shows the output path. Progress and **Cancel** replace the Export
button; at the end you get a toast (time, speed, encoder, measured loudness) and
a desktop notification. You can keep editing: the render works from a snapshot.

**Where outputs go**: `<folder>/<name>/`. The **Folder** row of the dialog
starts at the export folder setting, else the project's own
`.vodsmith/exports`. Type or **Choose…** another folder for this export;
**Use as default** keeps it for every export. **File > Settings…** shows and
changes the default too (**Choose…**, **Use project folders**), as does
`vodsmith library --exports DIR` (`--exports-in-project` goes back).
An output that would land on one of the project's recordings, game logs or
overlay images (also through a symlink or another spelling of the path), or
on the project file or its `.vodsmith` files other than `exports`, is refused
before anything is written.
CLI renders, shorts, text exports and thumbnail candidates follow the setting.

**Default preset**: **File > Settings… > Default export preset** picks the
preset the Export dialog starts on (e.g. `2160p60-hevc-cq`). The render
queue, the agent's `add_to_render_queue` and `vodsmith render` without
`--preset` use it too; `vodsmith library --preset NAME` sets it from a
terminal (an empty name goes back to the first preset).

**Fonts**: **File > Settings… > Default font** (an installed family:
**Choose…** lists the installed fonts with a filter, as the Assets tab's
picker does; picking one saves it. **Use Inter** goes back) is the font of titles, burned-in
short captions, new text and new outros. **This project's font** (same
window, with a project open) overrides it for that project (undoable; **Use
the default** clears it). Text already placed keeps the font it was given.

**Pick thumbnail** (Episode panel > **Thumbnail…**, or the card after an
export with candidates): the current thumbnail and the candidates, five
across. In a series with a thumbnail layout each candidate shows with the
layout applied, and a click makes it the episode's thumbnail at once
(**Adjust…** under it opens the placement window first: zoom, pan, title).
There, **Zoom** (the slider, **−**/**+**, or **1×**, **1.5×**, **2×**)
scales the screenshot up inside its slot, up to 8×; scrolling on the preview
does the same, and dragging it moves the frame. **Reset frame** goes back to
1× centred.
**Find candidates** (or **Find new candidates**) writes ten: the first and
last frame of the footage and the busiest moments.

**Thumbnails**: a series' thumbnail template (logo, episode number, title
over a frame) is edited from its page on the library, **Thumbnail
layout…** (also in the series' Edit window). A series with more than one
series logo draws the one each episode picks (Episode panel > **Series
logo**); the layout editor's **Preview with** Logo 1, 2, 3… shows the layout
with each of them without changing it. In the editor a text slot's box,
corner handles and click area follow its letters (measured on the preview,
outline included) rather than the whole slot, and a dragged slot snaps to
the canvas edges and centre lines and to every other slot's edges and
centres (hold Alt to place it freely). The preview draws the newest
episode's title (say a level number) so text is placed with real text;
**Preview title** in the inspector tries another (it is not saved). An
episode's thumbnail is
written as a JPG of at most 2 MB (YouTube's limit), and as a PNG beside it
when the PNG fits in 2 MB too: upload the PNG when there is one (it is
lossless), else the JPG. The CLI and the toast say which.

- `<name>.mp4`
- `<name>.srt` (if Captions)
- `chapters.txt`: only if the project has chapter markers. YouTube only treats a
  list as chapters if it starts at 0:00, has at least 3 entries and each is at
  least 10 s; you get a toast per broken rule but the file is still written
- `description.md`: the description text, the written guide line, the default
  description, the chapter list and a tags line (left out if all empty). Written on every export, and the
  same text is what `vodsmith youtube upload` sends. The description and tags
  are edited in the Episode panel (or the agent's `set_metadata`). A copy of
  the whole video's `description.md` is also written into the project folder
  (export folders get moved off the disk after upload), by exports and by
  `vodsmith export-text`
- **Default description**: standing text (playlist, members and social links)
  added under every video's own description, before the chapters. A series can
  have its own (series settings: *Default description*, *Default tags*, or
  `vodsmith series edit ID --default-description "..." --default-tags "a, b"`);
  otherwise the one in Settings is used. A short's video uses the series of
  the episode it was made from. The title pattern's placeholders work
  (`{series}`, `{ep}`, `{ep:03}`, `{subtitle}`, `{game}`). Default tags from the
  series and Settings are added to the video's own. It is added when the video
  is rendered or uploaded, not copied into the project, so changing it updates
  every video not yet uploaded; the Episode panel shows it greyed under the
  description. Text already pasted into a description is not added twice
- `thumbnails/` (if Thumbnails). Markers created with
  `vodsmith marker add --thumbnail` are used first, then activity peaks

Notes: video is rendered from the **original** recordings, so the originals must
still be where they were; audio uses the proxy WAVs (export fails with a clear
message naming `vodsmith proxies` if one is missing). Clips on **muted video or
overlay tracks are dropped** from the render. A missing video encoder is
reported in the dialog.

CLI equivalents: `vodsmith render`, `vodsmith thumbnails`, `vodsmith export-text`.

### YouTube: upload, link and update

File > **YouTube uploads…** (or `vodsmith youtube …`) works with the
channels signed in with `vodsmith youtube connect`: one, or several (see
[Several channels](#several-channels)).

#### Setting up: your own Google Cloud project

VODsmith ships no Google credentials. Each user makes their own OAuth client
in Google Cloud, once, and VODsmith talks to YouTube as that client. It is
free and takes about 15 minutes. Your own project means your own quota, and
nobody else's uploads count against it.

1. **Create a project.** In the [Google Cloud console](https://console.cloud.google.com/),
   use the project picker at the top: *New project*, any name ("VODsmith").
2. **Turn on the API.** *APIs & Services > Library*, search for
   **YouTube Data API v3**, *Enable*.
3. **Set up the sign-in screen.** *Google Auth Platform* (older consoles:
   *OAuth consent screen*):
   - *Branding*: an app name and your email as the support and developer
     contact.
   - *Audience*: user type **External**. While it is in **Testing**, add
     the Google account that owns the channel under *Test users*. A brand
     account channel is reached through the Google account that manages it,
     so add that account.
   - *Data access*: you can leave the scopes empty. VODsmith asks for
     `youtube.upload` and `youtube` when you sign in.
4. **Make the client.** *Clients > Create client*, application type
   **Desktop app**, any name, then **Download JSON**. That is the
   `client_secret_….json` file.
5. **Connect.** `vodsmith youtube connect --client ~/Downloads/client_secret_….json`.
   VODsmith copies the file into its config folder
   (`~/.config/vodsmith/youtube-client.json`) and opens the browser.
   - Google warns that it *hasn't verified this app*. That is expected for
     your own project: choose *Continue*.
   - Pick the channel to upload to. A brand account channel appears in the
     list too.
   - Allow the access. The sign-in token is saved next to the client file,
     readable only by you.

`vodsmith youtube status` (or the File > YouTube uploads… window) then
shows the channel and today's quota.

#### Several channels

Each `vodsmith youtube connect` (or **Connect another channel…** in the
uploads window) signs in to one channel: pick it on Google's channel list
when it asks. The first one becomes the **default** channel; signing in to
another adds it, and signing in again to one already on the list replaces
its sign-in.

- `vodsmith youtube channels` lists them: VODsmith's id for each (made from
  the channel's name; `connect --name ID` picks it), the default (`*`) and
  the quota left. `channels default ID`, `channels rename ID NEW` (the series
  that chose it follow) and `channels remove ID` (or **Make default** and
  **Remove** in the window) change the list. Removing one forgets its
  sign-in; its videos stay on YouTube.
- **Which channel a video goes to**: its own choice (`vodsmith episode
  --youtube-channel ID`), else its series' (`vodsmith series edit ID
  --youtube-channel CH`, or *YouTube channel* in the series dialog), else
  the default channel. Uploads, the render queue's "Upload when done", held
  uploads, linking, refresh and updates all use that channel's sign-in. Every
  `vodsmith youtube` command also takes `--channel ID` to choose one.
- **Quota is per Google Cloud project, not per channel.** Channels signed in
  with the same client share its 100 uploads and 10,000 units a day. A
  channel can have its own client instead (another Google Cloud project,
  with its own quota): `vodsmith youtube connect --own-client FILE`. Only do
  that with projects you run yourself; you do not need one per channel.
- The window lists the channels with their quota, and each video's row says
  which channel it goes to. The render queue shows it too on entries that
  upload when done.
- The files: `~/.config/vodsmith/youtube/channels.json` (the list),
  `youtube/channels/<id>/token.json` (each sign-in, readable only by you) and,
  for a channel with its own client, its `client.json`. A setup from before
  channels (one `youtube-token.json`) moves into the list as the default
  channel the first time a newer VODsmith runs; older versions then see no
  sign-in.

Things to know about a personal project:

- **Uploads are private** until the project passes YouTube's
  [API compliance audit](https://developers.google.com/youtube/v3/guides/quota_and_compliance_audits).
  The same audit is how you ask for more quota. Until then, publish them
  in Studio.
- **Testing mode signs you out after 7 days.** Google expires a Testing
  project's sign-in a week after it was given, so uploads then fail until you
  run `vodsmith youtube connect` again. To stop that, set the project to
  **In production** under *Audience*.
  - It keeps working unverified for your own account; you will see the same
    warning when you sign in.
  - Google's verification is only needed to open the app to the public.
- **Don't share your client file or put it in a repository.** Anyone with it
  can use your project's quota, and your project answers to YouTube's API
  policies for everything done with it. Each person running VODsmith should
  make their own project.

- **Upload** a rendered video with its title, description (without the
  `Tags:` line; tags go in YouTube's own field), tags and thumbnail
  (`vodsmith youtube upload -p DIR`, `--dry-run` first). Until the Google
  project passes YouTube's API audit, API uploads are private.
- **Waiting for quota**: the window shows how many uploads today's quota
  still takes. Google gives a project two daily allowances: 100 video
  inserts, one per upload, and 10,000 units shared by every other call
  (a thumbnail or a playlist entry takes 50 each, a lookup 1). Both reset
  at midnight Pacific, and each runs out on its own: an upload waits when no
  insert is left, or not enough units for its thumbnail and playlist entry.
  With the defaults that is 100 uploads with thumbnails a day. When Google
  gave your project other limits, tell VODsmith with `vodsmith youtube
  quota --insert-limit N` and `--limit N` (`--inserts N` and `--used N`
  correct today's counts). An upload it cannot take is held, not failed:
  its row says *waiting for quota* with the time it starts, and it uploads
  by itself a couple of minutes after the reset, in the order held, also
  when the editor was closed and opened again in between (the list is in
  `~/.config/vodsmith/youtube-held.json`). **Upload after reset** holds one
  when the quota is already short; **Don't upload** lets go of it. The top
  bar shows *YouTube: N waiting for quota* meanwhile. YouTube answering
  `quotaExceeded` holds it the same way.
- **Resuming**: a cancelled or failed upload carries on in the same YouTube
  session next time, but only with the settings it started with: if the
  title, description, tags, privacy or publish time changed meanwhile it is
  refused (the session cannot change them) and the row offers **Start over**
  (`vodsmith youtube upload --again`), a new session from the start. A
  session YouTube has expired is dropped, so the next try starts a new one;
  `--again` always does. The saved session address must be YouTube's
  upload endpoint, or VODsmith will not send the sign-in to it.
- **Playlists**: a series can name its YouTube playlist, and one for its
  shorts (`vodsmith series edit ID --playlist PL... --shorts-playlist PL...`,
  an id or a playlist link; `vodsmith youtube playlists` lists the channel's
  with their ids). An upload then adds the video to it (50 units more); a
  short goes in the shorts playlist only when the series has one.
  `vodsmith youtube playlist -p DIR` adds a video that is up already, unless
  YouTube has it in the playlist; without `-p` it does every linked project
  VODsmith has not added yet (`--dry-run` lists them). The game shown on the
  video can only be set in Studio: the API has no field for it.
- **Link published videos…** (`vodsmith youtube link`, then `--apply`) finds the
  channel's videos, Studio uploads included, that match projects not linked
  yet: same title, same length (within 2 s), or the series name and episode
  number in the title. Untick wrong matches before linking. One project:
  `vodsmith youtube link -p DIR --video URL`; `--unlink` forgets it. The link
  is kept in the project (`.vodsmith/youtube.json`), so it stays when the render
  is moved off the disk.
- **Refresh from YouTube** (`vodsmith youtube refresh`) reads the linked
  videos again: views, title, privacy. The window does it once each time it
  opens.
- **Update on YouTube…** (`vodsmith youtube update -p DIR [--thumbnail]
  [--dry-run]`) sends the project's title, description and tags, and with the
  tick the thumbnail, to its video, and a future release date as its publish
  time when the video is still private (a public or unlisted video is never
  taken back; `--no-schedule` leaves the time alone). Only what differs is
  sent; the panel shows each change first. About 53 units for the text and
  publish time together, 50 for the thumbnail.
- **Prep from the card** (`vodsmith youtube prep -p DIR`, `--dry-run` first;
  only with the `nox` feature): the video's Nox card is the source. Its title (an episode's name, a
  short's whole title) and due date go into the project as undoable edits
  (live in the editor when it has the project open), then the linked video
  gets the title, description, tags, thumbnail (`--no-thumbnail` keeps
  YouTube's) and publish time. A project with no video yet is only
  uploaded with `--upload`. The card gets a comment saying what was sent.
- The library's cards of linked videos show a red mark with the view count,
  with an amber dot when the project's title, description or tags differ from
  the video's. Linking and updating comment on the video's Nox card.

### Channel and series stats
Once videos are linked, the library page opens with **Channel** stats and
each series page with its own **Stats**, above the cards:
- tiles: views, views gained in the last 7 days (once a reading is a week
  old), likes, comments, public videos, and how many are still private or
  scheduled. A series also shows the average views per public episode and
  its shorts' views. Only public videos count.
- **Views by series** (library; click a bar to open the series), **Views per
  episode** and **Views a day since it went public** (series page; the second
  is fair to new episodes), and the views over time. Hover a mark for its
  numbers.
- YouTube only gives the totals as they are now, so each reading of a video
  is kept in `.vodsmith/youtube-stats.jsonl` (one an hour at most) and the
  lines over time grow a point a day. Readings come from **Read again** on
  either page, the YouTube window and `vodsmith youtube refresh`; the library
  page also reads them once a session when they are over 12 hours old (1
  quota unit per 50 videos). Linking a project to another video starts its
  history over.

### Shorts as their own videos
Accepting a short (or **Make video** on a short in the Shorts panel) makes it
its own 1080x1920 video with its own timeline and export. It is listed on
the series page under **Shorts** (not under the library's Videos), and the
Shorts panel then shows **Open video**. In it:
- each video clip has a **Zoom** punch-in that fills the height and follows
  the short's crop (Centre X keys); edit the keys to re-frame;
- the captions are title clips (preset **Caption**) on a **Captions** track,
  so a line can be fixed, moved or deleted (mute the track for none);
- the series logo is an image overlay on a **Logo** track, top centre.
  To change that for the whole series, place the logo (and the captions)
  once in a short video, then Episode panel > **Short layout** > **Save as
  series layout**: every short video made after that starts that way.
  **Use built-in layout** goes back to the top centre. Short videos already
  made keep their own placement.
It reuses the episode's proxies and transcripts, so nothing is computed
again. Later changes to the short in the episode do not reach its video. A
short's video gets no Nox card.

Image overlays are placed with the thumbnail layout's nine-point
**Position** grid (Add image overlay, and the overlay's edit window), and
snap to the margins and centre lines when dragged on the preview (hold Alt
to drag freely).

### Render queue

Queue several videos, from any series, and render them one after another in
the background while you keep editing.

- **Add to queue** in the Export dialog, next to Export, takes everything set
  there (preset, range, loudness, captions, thumbnails, folder). The video is
  queued **as it is now**; later edits are not in it until you click **Update**
  on its row (the row says "changed since queued").
- On a series page, right-click an episode card > **Add to render queue**, or
  **Queue unrendered** for every episode not exported since it last changed.
  They use that episode's last export settings, else the series' last ones,
  else the first preset; the output follows the export folder.
- **File > Render queue…** (or the top bar's "Render queue: N waiting") shows
  the queue. Nothing renders until **Render all** (or **Render** on one row).
  One render at a time, in order; an export started from the dialog goes
  first. Per row: Cancel, Skip, Retry, Remove, move up or down. **Pause**
  stops after the current render; **Clear finished** removes the done rows.
- Before each render the media is checked again; a video whose recording or
  audio copy is missing is marked failed with the reason and the queue goes
  on. Each finished video gets the usual toast and notification, and the end
  of the queue one notification with the tally.
- **Upload when done** on a waiting or rendering row uploads that video to
  YouTube once it rendered well: **private**, with its thumbnail, title,
  description and tags, and **no publish time** even when it has a release
  date (schedule it, monetise it and set members' early access in YouTube
  Studio). It goes up through File > YouTube uploads… (one upload at a time,
  while the next video renders) and counts against the day's quota (one the
  quota cannot take waits for the reset, see *Waiting for quota*); the toast
  gives the link and the video's Nox card gets a comment. It can be ticked
  while the video renders. Nothing goes up for a failed or cancelled render,
  or for a video that is on YouTube already.
  **Upload all when done** at the top ticks it on every row still to render
  (then it reads **Upload none**, to untick them all).
- Before a render starts, VODsmith checks the free space on the output's
  drive and refuses one that cannot fit, rather than failing near the end.
  The video is written twice (the render, then the MP4 with its AAC audio),
  so a render needs about twice the finished file free: an hour of 4K60
  HEVC CQ 16 asks for about 121 GB. Export, the queue and `vodsmith render`
  all check it.
- Quitting while it renders asks first; the video that was rendering starts
  over next time, the rest stays queued. The queue is kept in
  `~/.config/vodsmith/render-queue/` and never starts by itself.

CLI: `vodsmith queue add` (with `vodsmith render`'s options, plus
`--thumbnails` and `--upload`), `vodsmith queue list`, `vodsmith queue remove
<id>`, `vodsmith queue upload <id>` (`--off` to turn it off) and `vodsmith queue
run`, which renders the queue without the editor (it refuses while the editor
is rendering it); its uploads run beside the next render, and it waits for
them before it ends (for one waiting for the quota, until after the reset). The agent has `list_render_queue`,
`add_to_render_queue` (the open episode, or a saved one by `episode` folder
or `series` + `number`; with `upload: true`) and `start_render_queue`,
which asks the running editor to **Render all**: the queue window
opens and shows the run, and a toast says the agent started it. The editor
refuses while something renders (here or in `vodsmith queue run`) or with
nothing waiting; with no editor running the agent is told so and nothing
renders.

### Nox board (optional)

VODsmith can keep a card per video up to date on a board of a self-hosted
Nox server. This is an **optional build
feature, off by default**: a normal build has no Nox code at all (no
`vodsmith nox` command, no Tasks section, no `youtube prep`, nothing sent).
Build with it:

```
cargo build --release --features nox
```

Set up once:
1. The server, in the `nox` block of `~/.config/vodsmith/settings.json`.
   Without a `url` the sync is off.
   ```json
   "nox": { "url": "https://nox.example.com", "board": "YouTube" }
   ```
2. A Nox service token in `~/.config/vodsmith/nox-token` (mode 0600; it
   acts as your Nox user, so it is never put anywhere else).
3. A server with a private CA (Caddy's internal one): pin it with
   `vodsmith nox trust`. It shows the CA's SHA-256 fingerprint (fetched
   without the token, or from `--file root.crt`); compare it with the
   server's (`openssl x509 -noout -fingerprint -sha256 -in root.crt` there)
   and pin it with `vodsmith nox trust --fingerprint <it>`. It is kept in
   `~/.config/vodsmith/nox-ca.pem`. The token is only ever sent over a
   connection checked against that CA; with no pinned CA VODsmith refuses
   to connect (a server with a public certificate: set `"system_roots":
   true` in the `nox` block instead).

The board's names come from the same block; these are the defaults:

```json
"nox": {
  "url": "https://nox.example.com",
  "board": "YouTube",
  "ready_column": "Ready To Edit",
  "editing_column": "Editing",
  "processing_column": "Processing",
  "owner_columns": ["Scheduled"],
  "placeholders": ["XXX", "???", "TBD", "?"],
  "new_card_title": "XXX - {series} - {episode}",
  "waiting_label": "Waiting Scheduling",
  "upload_clears": ["Uploading"],
  "system_roots": false
}
```

Below, the column and label names are the defaults.

- **Linking**: a video finds its card by title (`<anything> - <series> -
  <number>`, e.g. "XXX - Testchar's Journey - 8"; a standalone video by
  its exact title), one no other video has. None: a card is made in Ready
  To Edit titled by `new_card_title`. Several: none is linked (the
  Tasks window says which). The link is kept in `.vodsmith/nox.json`.
- **Shorts**: a short's video links the card that depends on its episode's
  card and gives the short's range in its text ("Short from MUS 5 (YT-1217),
  30:29–30:50: …"), else the one with its title. None fits: no card is made.
  By hand: `vodsmith nox link -p DIR --card YT-1246`.
- **From the card**: a video without a release date takes the card's due
  date; an episode without a title takes the card's ("Ogre" in "Ogre -
  Spirit of Brightvale - 2"); a short still titled `Highlight …` takes its
  card's title.
- **Workflow**: a new episode or video goes to **Ready To Edit**, the first
  edit to **Editing**, an export to **Processing**, with the label of the
  column. Cards only move forward, and never out of **Scheduled** (the
  `owner_columns`).
  After an **upload** (the editor, the render queue's Upload when done,
  `vodsmith youtube upload`) the card gets a comment with the link, goes to
  **Processing** and is labelled **Waiting Scheduling** in place of its
  stage label (and "Uploading"): the video waits for you to schedule it in
  Studio. A card in Scheduled is left as it is.
- **Written**: the title (the placeholder stays until the video has an
  episode title), the due date from the release date, the cover (the newest
  exported thumbnail: its PNG when under 2 MB, else the JPG; the cover
  VODsmith put there before is deleted), a section of the description
  (between `<!-- vodsmith -->` markers; your own notes above it are left
  alone) with the video's YouTube link and state ("private, publishes Sat
  2026-11-08 10:00"), the summary and the YouTube description, and a comment after
  each export with what was made and the description and chapters to paste.
- The editor, the render queue, `vodsmith render` and the agent all update
  the card in the background; a Nox outage never stops editing or
  exporting. **Tasks** shows each video's last sync. `vodsmith nox status`
  shows what linking would do (reads only); `vodsmith nox sync [-p DIR]`
  brings the cards up to date now.

## 6. AI agent

An agent edits **the project you have open**; its changes appear live in the
editor and are marked as author `agent`.

### Connect Claude Code

```sh
claude mcp add vodsmith -- /path/to/vodsmith mcp
```

Without `-p` it follows the editor: each call goes to the episode open there
at that moment (`$XDG_RUNTIME_DIR/vodsmith/live.json`). It starts even with no
episode open, or no editor at all: the library tools (below) work then, and
the episode tools answer "no episode is open". With `-p /path/to/project` it
works on that one project instead:

```sh
claude mcp add vodsmith -- /path/to/vodsmith mcp -p /path/to/project
```

or in `.mcp.json`:

```json
{ "mcpServers": { "vodsmith": {
  "command": "/path/to/vodsmith", "args": ["mcp", "-p", "/path/to/project"] } } }
```

`vodsmith mcp` finds the running editor through `.vodsmith/lock` and
`.vodsmith/api-token` and forwards calls to it. With no editor running it opens
the project itself (and then you cannot open it in the editor until the agent
disconnects). Without `-p` it searches upward from the current directory.

Alternative, while the editor is open: MCP over HTTP at
`http://127.0.0.1:<port>/mcp` (port in `.vodsmith/lock`), header
`Authorization: Bearer <contents of .vodsmith/api-token>`. The port and token
change each time the editor starts, so prefer stdio.

The token file is `<project>/.vodsmith/api-token`, readable by you only
(mode 0600). It is removed when the editor closes the project; after a crash
it stays, but it is worthless then: every start makes a new token. Anyone who
can read it while the editor runs can edit the project, so do not share,
sync or commit a project's `.vodsmith/` folder (back up `project.vodsmith.json`
and your recordings instead). The editor's live file, request box and the
agent files live in `$XDG_RUNTIME_DIR/vodsmith/` (or `~/.config/vodsmith/`
without one), in a folder only you can open.

### Tools

Read: `project_status` (call first), `timeline_summary`, `transcript`,
`events`, `suggested_cuts`, `find`.

Suggest: `propose_cuts` (cuts the user reviews; the timeline is unchanged; the
preferred way), `apply_cuts` (accepts cuts; only when the user asked).

Edit: `split`, `ripple_delete`, `trim`, `move_clip`, `set_volume` (track `t3` or
clip `c12`; linear or `-6db`), `add_marker`, `add_chapter`, `add_title`,
`edit_title`, `set_metadata` (YouTube title, description, tags),
`set_release_date` (`YYYY-MM-DD` or `YYYY-MM-DD HH:MM`), `set_summary` (a few
sentences from the transcript), `get_episode`
and `set_episode` (series id, episode number, subtitle; empty string or episode
0 clears; the title follows the series' title pattern while it is empty or still
the generated one).

Series and episodes: series live in a library folder (default
`~/Videos/VODsmith`; `vodsmith library [--set DIR]` shows or sets it, saved in
`$VODSMITH_CONFIG_DIR/settings.json`). Each series is a folder
`<library>/<id>/` with a `series.vodsmith.json` record, and each episode is a
normal project in `<library>/<id>/episodes/ep<NNN>/`. Manage series with
`vodsmith series list|add|edit` or the Series section of the analysis settings
dialog. `vodsmith episode new --series ID [--number N] [--subtitle S]` creates
the next episode (one more than the larger of the series' last episode and its
highest episode folder) and prints its path; the start screen's series picker
does the same without asking for a folder. A series folder can be moved or
copied: a project finds its series by walking up to `series.vodsmith.json`, and
the library setting can point at the new place. An old
`~/.config/vodsmith/series.json` is imported once and renamed
`series.json.imported`. An existing project gets its series with `vodsmith
episode --series ID --number N --subtitle S` (also `GET/POST /v1/episode`). A
finished render moves the counter up (`max(last, episode)`), and the default
render name is `<series_id>-<NN>.mp4` (a short's video:
`<series_id>-<NN>-short<MM>.mp4`).

Library (no episode open needed): `list_series`, `create_series` (`id`,
`name`, optional `game`, `title_pattern`, `last_episode`, `log_character`),
`list_episodes` (`series`) and `create_episode`. `create_episode` sets up a
new video: `series`, optional `number` (default the next one) and
`subtitle`, `recordings` (absolute paths, placed in order), optional
`roles` (each audio stream's role, e.g. `["mix", "mic", "game"]`; default
the remembered ones) and `bookends` (default true: the series' intro and
outro). Every file is checked before anything is made. It answers with the
episode's folder; open it from the series page (the library page rescans
every few seconds). `add_recordings` (`recordings`, `roles`) puts more files
at the end of the open episode.

Background preparation: `create_episode` also starts making the new
episode's editing copies, waveforms and the rest at once, in the agent's
`vodsmith mcp` process, one episode at a time, so it is ready when you open
it (`prepare: false` skips that). `prepare_episodes` (`episodes` folders,
or every episode of a `series`) does the same for existing episodes, and
`library_jobs` shows each one's progress. The library page marks such an
episode "preparing editing copies…". Opening it meanwhile is fine: the
editor plays from the originals and waits for the agent to finish instead
of building the same copies twice; what the agent did not finish (it
disconnected) the editor resumes. An episode open in the editor is left to
the editor.

Outros: `render_outro` (`id`) renders a library outro like its page's
**Render…** and makes it the current `outro.mp4`, in the background
(`library_jobs` shows it). `update_outro` (`episodes`, a `series`, or
`all: true`) then puts the current outro on episodes that have an older
one, the editor's **Append outro** for each: `replaced`, `added`, `current`
(already up to date), `no_outro` or `skipped` (open elsewhere, not in a
series). The open episode is changed through the editor (one undo step);
closed ones directly, and their new outro's editing copies are made in the
background.

More library tools, all without an episode open:

- `find_new_recordings` (`folder`, default the folder the newest episode's
  recordings came from): files there that no project uses yet, with size,
  length and date, grouped by name with their parts in order (`EQ ABC 4-1`
  and `EQ ABC 4-2` are one group), and the series and episode number the
  name suggests (from the series' earlier recordings' names, else its id,
  name or initials).
- `set_episode_info` (`episode` folder; any of `subtitle`, `number`,
  `title`, `description`, `tags`, `summary`): the Episode panel's fields in
  one undo step. The episode open in the editor changes through the editor;
  a closed one is edited directly; one open in another VODsmith is refused.
- `episode_status` (`episode` or `series` + `number`): open or not,
  recordings (offline ones), editing copies and waveforms (missing, being
  prepared), transcripts, pending cuts, outro (current, outdated, none),
  rendered (current, changed since, never), the last export, its queue
  entry and its YouTube video. `list_episodes` gives each episode a short
  `status` (prepared, rendered, queued).
- `open_in_editor` (`episode` or `series` + `number`): the editor opens it.
  With another project open it refuses unless `replace: true`.
- `list_presets` and `set_default_preset` (`preset`): the export presets
  and the default, as in Settings.

`start_render_queue` and `open_in_editor` reach the editor through its
request box: the editor writes `editor.json` beside the live file
(`$XDG_RUNTIME_DIR/vodsmith/`) while it runs and answers the files the agent
puts in `requests/` there within a second.

The agent pill: `vodsmith mcp` keeps an agent file (with its background
work) that the editor reads, so the pill shows a connected agent on the
library page and in every episode, and the Tasks window lists its work; it
also sends the open episode a heartbeat every 30 s. The pill goes back to
"not connected" within half a minute of the agent disconnecting.

Analysis: `transcribe` (`assets`, `model`, `force`) queues transcription on the
editor's job queue and returns at once with which recordings were queued or
skipped; poll `transcript` for the result. It needs the editor open (over
`vodsmith mcp` with no editor it errors; use `vodsmith transcribe`).

Trim: `trim_ends` (`lead_in`, `tail_out`, `dry_run`) removes the dead air before
the first and after the last thing said, on every track, as one undo step.
Speech is the Mic stream only (transcript words if there is a transcript, else
the Mic silence, computed on demand; Discord and game audio never count, but
the window kept around a learned sound such as the ding does) and
is mapped through the edited timeline. Defaults 0.5 s in, 1 s out (Analysis
settings). `dry_run` returns the ranges and speech times and changes nothing;
`nothing_to_do` is true when both ends are already tight.

Grouping: `begin_group` / `end_group` make several edits one undo step (auto
closes after 60 s without an edit). Every response carries the project
`revision`; passing `expected_revision` refuses an edit if the project changed
underneath.

Times are strings: `1:02:03.5`, `90s`, `5400f`, or integer nanoseconds. Ids are
like `c12` (clip), `t3` (track), `a1` (asset), `s9` (suggested cut).

### In the editor

- **Agent pill** (top bar): hollow dot "Agent: not connected", green "Agent:
  connected", accent "Agent: working" (a request in the last 2 s).
- Each agent change pops a toast ("Agent: ...").
- **AGENT ACTIVITY (n)** (right panel): newest-first feed of what the agent did
  (last 50); click an entry to select the clips it touched.
- **Undo last agent group**: enabled only while the newest undo step is the
  agent's. A grouped request is one step. Ordinary Ctrl+Z also works.

### HTTP API

Loopback only (`127.0.0.1`, Host must be `127.0.0.1` or `localhost`), bearer
token required on everything. JSON in and out, with the revision in every
response. Reads: `GET /v1/status`, `/v1/timeline`, `/v1/transcript`,
`/v1/events`, `/v1/suggested_cuts`, `/v1/find`, `/v1/project`, `/v1/health`.
Writes (`POST`): `/v1/edit`, `/v1/undo`, `/v1/redo`, `/v1/transcribe`, `/v1/trim_ends`, one per tool above
(`/v1/split`, `/v1/propose_cuts`, ...), `/v1/groups/begin`, `/v1/groups/end`,
`/v1/undo_last_agent_group`.

```sh
P=~/videos/my-first-video
PORT=$(python -c "import json;print(json.load(open('$P/.vodsmith/lock'))['port'])")
curl -H "Authorization: Bearer $(cat $P/.vodsmith/api-token)" http://127.0.0.1:$PORT/v1/status
```

The CLI uses this API automatically when the editor is open (below).

## 7. CLI reference

Global options on every command: `-p, --project <DIR>` (default: search upward
from the current directory) and `--json` (machine-readable output and errors).
Write commands also take `--agent` (record as the agent) and
`--expected-revision <N>`. Times: `1:02:03.5`, `90s`, `5400f`. Ids: clips `c12`,
tracks `t3`, assets `a1`. Never run bare `vodsmith` in a script: it opens the
window.

**When the editor has the project open**: edit commands, undo/redo, `status`,
`timeline` and the read commands (`transcript`, `events`, `cuts`, `find`) go
through the running editor's API, so changes show up live. Commands that open
the project file themselves (`add`, `add-streams`, `render`, `thumbnails`,
`roughcut` when it analyses) fail with `lock_held` while the editor has it; do
those from the editor, or close it. `proxies` and `roughcut --dry-run
--no-analyze` only read.

| Command | What it does | Example |
|---|---|---|
| `new <DIR>` | Create a project (`--fps`, `--size`) | `vodsmith new ~/v/run1 --fps 60 --size 2560x1440` |
| `status` | Path, revision, duration, tracks, clips, undo depth | `vodsmith -p ~/v/run1 status` |
| `timeline` | List clips on every track | `vodsmith timeline --json` |
| `undo` / `redo` | Step the history | `vodsmith undo` |
| `add <FILES>...` | Probe, place at the end, build proxies and waveforms (`--roles mix,mic,game`, `--only-roles mic,game`, `--no-wait`) | `vodsmith add "2026-10-22 20-00-00.mkv"` |
| `add-streams [ASSETS]...` | Add the missing audio-stream clips of recordings already in the project | `vodsmith add-streams a1` |
| `proxies` | Build missing proxies and waveforms | `vodsmith proxies` |
| `jobs [list\|cancel ID\|retry ID\|resume]` | The background job queue and its saved jobs | `vodsmith jobs --json` |
| `transcribe [ASSETS]...` | Whisper transcript of the Mic track (`--model`, `--force`, `--no-wait`; transcribe builds only) | `vodsmith transcribe --model small.en` |
| `voiceover find\|list\|boost` | The game's voice-over: transcribe the Game track for it, list it, boost the Game track over it (`--db`, `--track`; `--first` also over the mic, with the Mic ducked under it) | `vodsmith voiceover boost --db 6` |
| `render` | Export to MP4 (`-o`, `--preset`, `--bitrate`, `--from`, `--to`, `--normalize`, `--lufs`, `--srt`, `--encoder auto\|nvenc\|software`) | `vodsmith render --preset 1440p60-hevc --normalize --srt` |
| `thumbnails` | Write up to 12 PNG candidates (`-o`, `-n`, `--no-analyze`) | `vodsmith thumbnails -n 6` |
| `export-text` | Write `chapters.txt` and `description.md` without rendering (`--out`, `--from`, `--to`) | `vodsmith export-text` |
| `roughcut` | Propose dead-air cuts, never applies them (`--dry-run`, `--no-analyze`, `--min-cut`, `--threshold`; `--edited` scores the timeline as cut, `--pauses S` also tightens mic pauses; `--voice-over` puts the game's voice-over first) | `vodsmith roughcut --min-cut 6` |
| `transcript` | Transcript lines on the timeline (`--start`, `--end`, `--limit`, `--cursor`) | `vodsmith transcript --start 90s --end 5m` |
| `events` | Game log events (`--kind fight\|death\|level_up\|loot\|zone`) | `vodsmith events --kind death` |
| `cuts` | Suggested cuts (`--status pending\|accepted\|rejected`, `--min-confidence`) | `vodsmith cuts --status pending` |
| `find <QUERY>` | Search transcript text and event labels | `vodsmith find "boss"` |
| `models list` / `models download <NAME>` | Whisper models | `vodsmith models download medium.en` |
| `update` | Install the newest release (AppImage only; `--check` only reports) | `vodsmith update --check` |
| `mcp` | MCP server on stdio for an agent | `vodsmith mcp -p ~/v/run1` |
| `split <TIME>` | Split all clips under a time, or `--clip` ones | `vodsmith split 1:30` |
| `trim-ends` | Remove dead air before the first and after the last word (Mic stream; `--lead-in 0.5s`, `--tail-out 1s`, `--dry-run`, `--agent`, `--expected-revision`) | `vodsmith trim-ends --dry-run` |
| `cut <START> <END>` | Ripple-delete a range on every track | `vodsmith cut 1:30 1:45` |
| `lift <CLIPS>...` | Remove clips, leave a gap | `vodsmith lift c12 c13` |
| `trim <CLIP> in\|out <TIME>` | Move a clip edge (`--ripple`) | `vodsmith trim c12 out 2:00 --ripple` |
| `move <CLIPS>... --by <DELTA>` | Move clips and linked clips (`--to-track`) | `vodsmith move c12 --by=-2s` |
| `slip <CLIP> <DELTA>` | Slide the source under a fixed clip position | `vodsmith slip c12 1s` |
| `marker add <TIME> <NAME>` / `rm <ID>` / `rename <ID> <NAME>` | Markers (`--thumbnail` marks a thumbnail frame) | `vodsmith marker add 45s "boss pull" --thumbnail` |
| `chapter add <TIME> <NAME>` | Chapter marker | `vodsmith chapter add 0 Intro` |
| `title add <START> <TEXT>` | Title on an overlay track (`--end` or `--duration`, `--style lower_third\|center\|top`, `--size`, `--track`) | `vodsmith title add 5s "Boss fight" --duration 3s` |
| `title edit <CLIP>` | Change text, `--style`, `--size` | `vodsmith title edit c20 --text "Wipe"` |
| `volume <TRACK\|CLIP> <GAIN>` | Gain: `0.5`, `1.5` or `-6db` | `vodsmith volume t4 -6db` |
| `mute` / `unmute` / `solo` / `unsolo <TRACK>` | Track mix | `vodsmith mute t5` |

Note: attaching a game log from the CLI is `vodsmith logs find|attach|folder`,
in `eq-logs` builds only (see "Game logs" in section 4). There is no CLI
command to set the video metadata or change analysis settings; use the editor
(settings) or the agent (`set_metadata`).

Environment variables you may need: `VODSMITH_MODELS_DIR`,
`VODSMITH_TRANSCRIBE_MODEL`, `VODSMITH_NVENC_SESSIONS` /
`VODSMITH_NVENC_PROXY_SESSIONS` (see the NVENC note in section 1). Logging is
`RUST_LOG` (default `warn`), e.g. `RUST_LOG=vodsmith=debug vodsmith -p ~/v/run1`.

## 8. Known limitations and where things live

Limitations (from the code and docs):

- **Transcription needs a build with `--features transcribe` or
  `transcribe-cuda`**, plus a downloaded model. Without CUDA (`transcribe`) it
  runs on the CPU: roughly 2x realtime for `medium.en` (about 41 min for 90 min
  of audio), faster for `small.en`. GPU speed was never measured. Only the Mic
  stream is transcribed, English only.
- **The EverQuest log parser is unverified on real logs.** Its patterns were
  written from the documented format; no real `eqlog_*.txt` has been checked,
  so expect missed or wrong events. EverQuest is the only game supported.
- **The preview ignores track mute for video**: the preview still shows clips
  on a muted video track (only audio mute/solo/gain are applied in playback),
  while export drops muted video and overlay tracks. The editor has no M/S
  buttons for video tracks; mute them with `vodsmith mute tN`.
- The preview is the 960x540 proxy, not the original.
- Video metadata (title, description, tags) cannot be edited in the UI or CLI.
- The Library tab is a placeholder.
- Export presets: H.264 and HEVC only (no AV1).
- Recordings shorter than one project frame are refused.
- A project can be open for writing in one process at a time; a stale lock from
  a crash is replaced automatically, but a recycled pid can make one look live
  (delete `.vodsmith/lock`).
- Only the Mic stream of a recording gets transcribed; other speakers (Discord)
  do not.

Where files live:

| Path | Contents |
|---|---|
| `<project>/project.vodsmith.json` | The project (source of truth, written atomically) |
| `<project>/.vodsmith/cache.db` | SQLite analysis cache (transcripts, silence, activity, events, waveforms, ...) |
| `<project>/.vodsmith/proxies/<key>/` | `video.mov` and `audio_<n>.wav` per recording |
| `<project>/.vodsmith/exports/<name>/` | Rendered MP4, SRT, chapters, description, thumbnails (unless an export folder is set) |
| `<project>/.vodsmith/journal.jsonl` | Edit/undo journal |
| `<project>/.vodsmith/analysis.json` | Analysis settings |
| `<project>/.vodsmith/view.json` | In / Out marks |
| `<project>/.vodsmith/lock`, `api-token` | Who has the project open, API port and token |
| `~/.config/vodsmith/presets.json` | Your export presets |
| `~/.config/vodsmith/track-roles.json` | Remembered audio role layouts |
| `~/.local/share/vodsmith/models/` | Whisper models (or `$VODSMITH_MODELS_DIR`) |

The recent-projects list is kept by the editor's own window storage (not one of
the files above).

### Upgrading from Cutline

VODsmith was called Cutline before. A newer build carries on with what the old
one left, without moving any project:

- **Config and data folders.** The first time it runs, VODsmith renames
  `~/.config/cutline` to `~/.config/vodsmith` and `~/.local/share/cutline`
  (models, window state, recent projects) to `~/.local/share/vodsmith`, and
  leaves a `cutline -> vodsmith` link in place of each, so an older build
  still finds them. If the new folder already exists, nothing is moved. If the
  rename fails, the old folder is used where it is (with a warning in the
  log). `$VODSMITH_CONFIG_DIR` skips this. The cache (`~/.cache/cutline`) is
  not moved; delete it when you like.
- **Projects** made by Cutline (`project.cutline.json` and `.cutline/`) open,
  edit and save under those names for good; only new projects get
  `project.vodsmith.json` and `.vodsmith/`. The same goes for
  `series.cutline.json`, `video.cutline.json` and `outro.cutline.json`. The
  library, the CLI's project search, the render queue and the agent find both.
- **The library folder** now defaults to `~/Videos/VODsmith`. One set in
  Settings (`library_dir`) or `$VODSMITH_LIBRARY_DIR` is used as before; nothing
  is moved.
- **Environment variables** are now `VODSMITH_*` (`VODSMITH_CONFIG_DIR`,
  `VODSMITH_LIBRARY_DIR`, `VODSMITH_MODELS_DIR`, ...); the `CUTLINE_*` names are
  no longer read.
- **Nox cards**: the section between `<!-- cutline -->` markers is replaced by
  one between `<!-- vodsmith -->` markers on the next sync.
- **The binary is `vodsmith`**: re-run `scripts/install-desktop.sh` (it also
  removes the old Cutline launcher), and re-add the MCP server
  (`claude mcp remove cutline`, then `claude mcp add vodsmith -- /path/to/vodsmith mcp`).
