# 0001 – Step 1: questions, answers and risks

Status: approved 2026-10-21 (all proposals accepted as written).

The first design review of the briefs in `docs/briefs/`: open questions with
the answers chosen, and the main technical risks. Later decisions and the
code may have moved on; the briefs and this record explain why things are
the way they are.

## Setup
- **Q1 Phases.** P1 engine spike. P2 core model, project I/O, undo journal,
  ingest (probe, proxies, waveforms), engine crate, basic CLI. P3 editor UI
  (timeline, preview, transport, edit ops, keys). P4 analysis (transcript,
  silence, logs, scene, dead-air cuts, text-based editing). P5 agent
  API/MCP and export (chapters, description, thumbnails, SRT). P6 Shorts.
- **Q3** An existing EverQuest log parser is used as a format reference
  (game log import is now an optional feature).

## Contradictions resolved
- **Q4** Dead-air detector output lives in SQLite. `SuggestedCut`s exist in
  the project file only once materialised by a "generate rough cut" command
  (or `propose_cuts`), with author, reason, confidence and status.
- **Q5** Each agent write call is one undo group by default.
  `begin_group`/`end_group` (with a group id) span calls; open groups
  auto-close after 60 s idle or on disconnect.
- **Q6** Undo is strictly linear. "Undo last agent group" is enabled only
  when that group is on top of the stack.
- **Q7** The only keyframes in v1 are linear crop positions for Shorts.

## Model design
- **Q8** `EditCommand` is a serde-serialisable enum; `apply` returns the
  inverse `EditCommand`. Journal persists across restarts.
- **Q9** Project has a rational frame rate. Edit positions snap to frame
  boundaries `round(n * 1e9 * den / num)` ns, in `vodsmith_core::time`.
  Project resolution/fps default to the first recording; other clips scale.
- **Q10** Suggested cuts, transcript lines and game events are anchored in
  source time (asset + source range) and mapped through clips to timeline
  time. Suggestions whose source is no longer on the timeline are "stale".
- **Q11** `Clip` has `stream_index` and `link_group: Option<LinkId>`.
  Ripple deletes (incl. transcript deletes and accepted cuts) apply to all
  tracks.
- **Q12** Revision = monotonic `u64`, bumped on every applied command,
  including undo/redo.

## Plumbing
- **Q13** App writes `.vodsmith/lock` (pid, port). CLI / stdio MCP bridge use
  the API when the lock is live; otherwise take the lock and open the file.
- **Q14** Single executor is the only writer; no lock held across `.await` or
  engine calls; UI renders from a snapshot cloned on revision change; change
  notifications via in-process `tokio::broadcast`.
- **Q15** Cache key = size + mtime + blake3(first, middle, last 16 MB).
- **Q16** Log clock offset from OBS filename timestamp, then container
  `creation_time`, then mtime − duration; always shown with nudge and
  click-to-align. Log times are local time.
- **Q17** Support ingesting OBS HEVC directly as well as DNxHR; measure in
  the spike.
- **Q18** Benchmark whisper `medium.en` vs `large-v3-turbo` (verify
  whisper-rs support and Blackwell CUDA builds first). GPU jobs run one at a
  time.
- **Q19** Loudness: two-pass, measure final mix, apply one master gain.
  Element choice (`audioloudnorm` vs ffmpeg `loudnorm`) to be verified.

## Top risks (ranked)
1. GES routing a specific audio stream of a multi-audio file to a track.
   Mitigation: extract each audio stream to its own lossless file at ingest.
2. Preview responsiveness (seek < 150 ms, scrub ≥ 15 fps, edit refresh
   < 300 ms). All-intra proxies required.
3. Seamless cut points and long-run A/V sync.
4. Faster-than-real-time render at 1440p60 (CPU DNxHR decode, CPU
   compositor, disk throughput).
5. Time-model correctness (frame snapping, linked ripple, source anchoring,
   journal replay). Property tests from day one; snap transcript cuts to
   inter-word gaps.
