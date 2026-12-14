# 01 – Architecture brief

## Principles
1. The project model is the single source of truth and is engine-agnostic.
2. Every edit is a command. UI, CLI and agent all use the same commands.
3. Analysis is cached and re-derivable; never stored in the project file.
4. The engine is replaceable (GES now; custom ffmpeg/wgpu if the spike fails).

## Crates and responsibilities
**vodsmith-core**
- Types: `Project`, `Timeline`, `Track` (Video | Audio | Overlay), `Clip`
  (source asset, source in/out, timeline start, track), `Marker`,
  `SuggestedCut`, `Asset`.
- `EditCommand` trait: `apply(&mut Project) -> Result<Inverse>`; undo journal
  stores inverses with author and timestamp.
- Ripple and overwrite semantics defined here, fully unit-tested.
- Project I/O: `project.vodsmith.json`, with a `schema_version` and migrations.

**vodsmith-media**
- Probe assets (duration, streams, audio track layout).
- Generate proxies (540p, fast-decoding codec) and map proxy <-> original.
- Waveform peaks per audio track (stored as compact binary blobs in SQLite).
- Transcription of the mic track with word timestamps.
- Silence detection (per-track RMS with thresholds and minimum duration).
- Scene/activity detection (frame difference score).
- Game log import: pluggable parsers (`LogParser` trait). EverQuest first.
  Needs a clock offset between log time and recording time (auto-estimated
  from recording file timestamps, manually adjustable).
- All jobs run on a background job queue with progress reporting and
  cancellation; results go to the SQLite cache keyed by asset hash.

**vodsmith-engine**
- Builds a GES timeline from the core `Timeline` (rebuild or incremental
  sync; decide in the spike).
- Preview: frames delivered to the app (appsink → egui texture to start),
  audio out through GStreamer's audio sink.
- Seeking, play/pause, rate, frame stepping, loop range.
- Render: same timeline, originals instead of proxies, encoding profile with
  NVENC.

**vodsmith-api**
- Holds an `Arc<RwLock<ProjectSession>>` shared with the app.
- MCP tools and HTTP endpoints both call `EditCommand`s (see brief 05).
- Pushes change notifications so the UI refreshes when the agent edits.

**vodsmith-app**
- egui UI (see brief 06). Owns the session, engine handle and job queue.
- Also hosts the CLI subcommands, which talk to a running app via the local
  API, or open the project file directly if no app is running.

## Data on disk
```
MyEpisode/
  project.vodsmith.json     project model (source of truth, diffable)
  .vodsmith/
    cache.db               SQLite: analysis results, waveforms, transcripts
    proxies/               proxy media
    exports/               rendered outputs
```
Episodes of a series live inside a series folder in the library; see
brief 08.

## Concurrency
- UI thread: egui. Engine runs its own GStreamer threads/main loop.
- Tokio runtime for api and job queue.
- Project edits are serialized through one command executor.

## Open decisions (resolve during spike or Step 1)
- GES timeline sync: full rebuild on edit vs incremental updates.
- Proxy codec choice (H.264 all-intra vs MJPEG vs low-res DNxHR).
- Whether waveforms are drawn from cached peaks only, or at higher zoom
  re-computed on demand.
