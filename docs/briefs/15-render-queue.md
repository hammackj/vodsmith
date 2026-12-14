# 15 – Render queue

Written 2026-10-27: queue up several videos, then render them all at once.
Before this the Export dialog rendered one video, of the open project, and
the only queued renders were shorts (brief 10). The CLI could render
projects one after another from a shell loop.

Today an export (`ui/export.rs`):
- checks the request and the media (`export::start`, the preflight);
- writes captions, chapters and the description beside the video, and
  optionally the thumbnail candidates;
- renders from a snapshot of the project, so editing can go on;
- at the end moves the series counter on (`record_episode_done`), sends a
  desktop notification and shows a toast with the speed and loudness.

The queue keeps every one of these steps for each video.

## 1. What a queued video is
An entry in the render queue is one export request, as the Export dialog
makes it, frozen when it is added:

| Field | What |
|---|---|
| project | the project folder, and its series and episode (for the label and the counter) |
| request | preset (and bitrate), range, loudness, captions, thumbnails, output path |
| snapshot | the project as it was when queued, saved with the entry |
| added | when; the project's revision then |

The **snapshot** is what renders, the way an export now renders the
snapshot taken when Export was clicked. Edits made after queuing are not in
it. The queue says so: "changed since queued (revision 812 → 840)", with
**Update** to take the project as it is now. An entry whose project is
open and unsaved takes what is on screen, as Export does.

The queue is the user's, not a project's. It lives in the config directory
(`<config>/render-queue/`: `queue.json` plus a snapshot file per entry) and
survives a restart. Its entries can come from any series.

## 2. Running it
- Entries **wait** until **Render all** (or **Render** on one entry). Adding
  never starts a render by itself.
- **One render at a time**, in order. The x264 CRF preset uses every core,
  and NVENC has its own permit (`vodsmith_core::gpu`). Shorts queued in the
  jobs panel still wait for the encoder as now.
- The editor runs the queue in the background. You can keep editing, switch
  episodes or sit on the library page. Each render reads its own snapshot
  and media, never the open project.
- Before each entry the media is checked again: originals online, audio
  editing copies present (see `ingest::missing_media`). An entry that
  cannot render is marked **failed** with the reason, and the queue moves
  on.
- Per entry: **Cancel** (the running one), **Skip**, **Retry** (failed or
  cancelled), **Remove**, and move up or down. **Pause** stops after the
  current render.
- When one finishes it gets the same toast and notification as an export.
  When the queue is done, one notification sums it up: "3 rendered, 1
  failed".
- Quitting while the queue runs asks first, like a running export. The
  rest stays queued for next time; the one that was rendering starts over.
- A restart never starts the queue by itself. The top bar says "Render
  queue: 2 waiting".

## 3. Adding to the queue
- **Export dialog: Add to queue** next to Export. It takes everything set
  in the dialog (preset, range, loudness, captions, thumbnails, folder).
- **Library: an episode card's menu > Add to render queue** (and **Add
  unrendered episodes** on a series page). These use the settings of that
  episode's last export, else the series' last used preset, else the default
  preset. The output path follows the export folder setting.
- Adding an episode that is already queued replaces its entry.

## 4. The Render queue window
Opened from the top bar's queue indicator, or **File > Render queue…**.
One row per entry: thumbnail, "My Series #7", the preset, the
output path, its state (waiting, rendering 42 %, done in 6 min, failed:
why, changed since queued) and its buttons. At the top: **Render all /
Pause**, the total time estimate (from each preset's speed on earlier
renders, when there is one), and **Clear finished**.

## 5. Agent and CLI
- `vodsmith queue add [-p DIR] [--preset …] [--from/--to] [--normalize]
  [--srt]`, `vodsmith queue list`, `vodsmith queue remove <id>`, and
  `vodsmith queue run`.
- `run` renders the queue without the editor. It refuses while a running
  editor owns the queue (a lock in the queue folder), and the reverse.
- MCP: `list_render_queue` and `add_to_render_queue` for the open project.
  The agent never starts the queue; the user does.

## Not in scope
Running two renders at once, rendering on another machine, shutting the
computer down afterwards, scheduling a start time, and queuing shorts here
(they keep their own jobs).
