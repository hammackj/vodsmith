# 0003 – Step 3: engine spike results and GES go/no-go

Spike: a throwaway crate, since removed from the repository (plan in
`0002-engine-spike-plan.md`). File names below refer to its raw JSON results,
which were never committed.

**Recommendation: GO with GES**, with the workarounds and caveats below. All
eight acceptance criteria pass on the capture machine. The one weak spot,
fast scrubbing on heavily cut timelines, is a UI-policy problem, not a
reason to switch engines. Criterion 7 still has to be re-measured on a
slower editing machine.

## Setup
- Machine: RTX 4080 Super, Ryzen 9 3950X, KDE Plasma on Wayland. Monitors run
  at 60, 100 and 144 Hz.
- GStreamer and GES 1.28.8, gstreamer-rs 0.25, eframe/egui 0.37 (wgpu).
- Media:
  - Synthetic DNxHR HQ clips with a frame code burned into every frame and
    test tones (see 0002).
  - One real OBS gameplay recording: HEVC 1440p60, 18 minutes,
    5 AAC tracks (Mix, Music, Game, Voice, Discord).
- Timeline under test: A 10–310 s placed at 0 and B 15–315 s placed at 300 s,
  giving 10:00 with one hard cut. The real footage uses 60–360 s and
  400–700 s of the recording.
- Audio went to the real output device, muted (`pulsesink mute=true`). A
  PipeWire null sink drives the audio clock unevenly and produced spurious
  dropped frames, so it is unsuitable for benchmarks.

## Acceptance criteria

Full synthetic run: `results/bench-1792634494.json`. Renders:
`render-1792624978.json` (synthetic) and `render-1792626447.json` (real).

| # | Criterion | Result | Verdict |
|---|---|---|---|
| 1 | 60 fps playback from proxies, 5 min, report drops | Full 10 min (36,000 frames): 14 frames missing (0.04%): 9 in the first 5 min, 11 QoS drops, 0 wrong frames. Isolated single frames except one 4-frame run at 276 s. Lateness p50 0.1 ms, p99 1.8 ms, max 36 ms | **Pass, marginal** (see note 1) |
| 2 | Seek under 150 ms | 100 random seeks: p50 55.8 ms, p95 57.8 ms, max 58.6 ms; 0 timeouts. Within a clip 3–4 ms; across clips ≈ 55 ms (≈ 107 ms in earlier runs). Appsink to texture upload under 1 ms | **Pass** |
| 3 | Scrubbing at 15 fps or more | 2-clip timeline: 57 fps at 1×, 60 fps at 10×, 53 fps at 60×. 300-clip timeline: 55 / 49 / 18 fps; slowest 1 s bucket at 60× was 15 fps (9.7 fps in an earlier short run) | **Pass**; 60× across many cuts is marginal (note 3) |
| 4 | A/V within ±1 frame after 10 min | 599 beep/frame pairs over 10 min: offset 0.02 ms (1 sample) throughout; first-minute and last-minute means identical, so there is no drift | **Pass** |
| 5 | Cut without gap or pop | Frames 17998 → 18002 read 118598, 118599, **300900**, 300901, 300902 (exact). Audio: 0 timestamp gaps, 0 silence runs, 0 sample jumps, 0 discontinuity flags | **Pass** |
| 6 | Edit while paused under 300 ms | Trim: commit 8 ms, new frame shown in 21 ms p50 / 33 ms max. Move: 22 ms p50 / 30 ms max. 300-clip timeline incremental trim: 17 ms | **Pass** |
| 7 | 10-min NVENC render faster than real time, matches preview | Synthetic DNxHR: 308 s GES + 53 s ffmpeg AAC = 360 s (**1.66× real time**). All 36,000 frames carry the expected code, cut exact at frame 18000, audio offset 0.02 ms over 599 beeps (ffmpeg as ground truth). Real HEVC: 149 s + 23 s = 173 s (**3.5×**). Encoder `nvh264enc` confirmed | **Pass on the 4080 Super**; slower machine pending |
| 8 | Independent mic and game mute and volume | Both on: mic 0.51, game 0.30 (expected 0.5 / 0.3). Mic muted: mic 0.012 (game-tone leakage into the 1 kHz bin), game 0.30. Game muted: game 0.000, mic 0.50. Mic at 0.5: mic 0.26, game 0.30 | **Pass** |

Initial load: timeline built in 39 ms, first frame shown at 197 ms.

**Note 1: playback drops.** The 14 missing frames are spread across the run
rather than clustered at the cut or at start-up, and there are 11 QoS drops.
The real-footage run below, with a quieter desktop, dropped 1 frame in 10
minutes.
The user was using the desktop during the run, and the UI side shows
compositor hiccups too: 450 display intervals over 34 ms in 10 minutes. The
lateness profile (p99 1.8 ms) shows the pipeline itself keeps up easily, so
these look like scheduling stalls on a shared desktop rather than decode
cost. One 4-frame hitch in 10 minutes would be noticeable once. Mitigations
for the real engine:
- A 2–3 frame queue between the appsink and the UI, instead of a single
  latest-frame slot.
- `max-lateness` tuned so a late frame is still shown rather than dropped.

Neither changes the GES decision.

**Note 3: fast scrubbing across many cuts.** Each cross-clip seek
rebuilds the composition's decode stack. On a timeline with a cut every
2 s, 60× scrubbing crosses a cut on almost every update.

### Real footage (the OBS recording, `results/bench-1792635186.json`)
The same benches ran on MJPEG proxies of the OBS recording, with the
desktop lightly used. Real footage has no frame codes or test tones, so
criteria 4, 5 and 8 are covered only by the synthetic run. Scrub rates here
count frames presented at the expected position; the frame contents can't be
checked.

| # | Result |
|---|---|
| 1 | 10 min: **1 frame missing of 36,000**, 0 in the first 5 min; 1 QoS drop. Lateness p99 0.8 ms, max 21 ms. Display interval p50 16.7 ms, p99 19.7 ms |
| 2 | 100 seeks: p50 58.0 ms, p95 61.1 ms, max 65.2 ms |
| 3 | 2-clip timeline: 62 fps at 1×/10×/60×. 300-clip timeline: 59 / 52 / 18 fps (slowest 1 s bucket at 60×: 14 fps) |
| 6 | Trim 11.5 ms p50 / 15.6 ms max; move 11.8 / 13.9 ms. 300-clip incremental trim 14 ms; full rebuild 662 ms |

This supports note 1: with the desktop quiet, playback of real gameplay
proxies is effectively drop-free (1 frame in 10 minutes).


## Things the brief asked about

### Elements and packages (CachyOS)
| Role | Element | Package |
|---|---|---|
| Timeline, composition | GES, `nlecomposition`, `nlesource`, GES smart mixers | `gst-editing-services` (**not installed by default**) |
| Demux and mux | `qtdemux`, `matroskademux`, `qtmux`, `wavparse`, `wavenc` | `gst-plugins-good` |
| MJPEG proxies | `jpegenc`, `jpegdec` | `gst-plugins-good` |
| NVIDIA encode/decode | `nvh264enc`, `nvh265dec`, `nvh264dec`, `nvjpegdec` | `gst-plugins-bad` (nvcodec; needs the driver's `libnvidia-encode` and `libnvcuvid`) |
| DNxHR and AAC decode | `avdec_dnxhd` (CPU), `avdec_aac` | `gst-libav` |
| Conversion, app sinks, encodebin | `videoconvertscale`, `audioconvert`, `appsink`, `uridecodebin`, `encodebin2` | `gst-plugins-base` |
| Audio out | `pulsesink` (talks to PipeWire's Pulse server) | `gst-plugins-good` |

Encoder choice: `nvh264enc` (rank primary+1) outranks `x264enc`, so
encodebin picks NVENC with no extra configuration; the spike checks which
encoder actually ran. There is no NVDEC path for DNxHR, so the render decodes
on the CPU (`avdec_dnxhd`). That is the render bottleneck on DNxHR sources.

### OBS HEVC ingest (Q17)
Direct HEVC ingest works:
- `nvh265dec` decodes the HEVC.
- All 5 AAC streams are extracted to WAVs.
- Proxy generation runs at 5.6× real time.

Proxy size for real gameplay at MJPEG quality 85 and 960×540 is about
34 Mbit/s, roughly 15.5 GB per 90 minutes. That's acceptable, but worth a
setting.

### Update (2026-10-24): proxies are H.264, not MJPEG
The MJPEG proxy turned out to be too big (a 60-minute 60 fps EQ recording
made 24.6 GB). New proxies are 960x540 H.264 in `video.mp4` (moov first),
still at the source frame rate, with a keyframe every 15 frames, no B-frames
and constant quality. Encoder `nvh264enc` (GStreamer 1.28: `gop-size=15
bframes=0 rc-mode=vbr const-quality=28 preset=p4 tune=high-quality`),
fallback `x264enc` (`key-int-max=15 bframes=0 pass=qual quantizer=22
speed-preset=veryfast tune=fastdecode`; its `bitrate` property also caps
constant quality, so it is raised to 50 Mbit/s). Playback decodes with
`nvh264dec`. Legacy `video.mov` MJPEG proxies stay valid and keep playing;
`vodsmith proxies --rebuild` converts them, and the project setting
`proxy_codec` (`h264` | `mjpeg`) chooses what is built. The cache hash
includes the codec.

Measured on a 120 s `-c copy` cut of an OBS gameplay recording (2560x1440 HEVC
60 fps, 5 audio streams; RTX 4080 Super; `vodsmith proxies --rebuild` wall
time, which includes the audio WAVs and waveforms, a few seconds of it):

| Proxy | Video size | Build | Seek median / max (`preview_bench`) |
|---|---|---|---|
| MJPEG q85 | 725 MB (48 Mbit/s) | 23.0 s | 5 ms / 6 ms (`jpegdec`) |
| H.264 NVENC | 67 MB (4.5 Mbit/s) | 12.4 s | 10 ms / 12 ms (`nvh264dec`) |
| H.264 x264 fallback | 64 MB (4.3 Mbit/s) | 16.0 s | 7 ms / 11 ms (`nvh264dec`) |

That is about 1/11 of the size. 30 s of playback at 60 fps shows every frame
(0 gaps, 0 dropped). Costs: the first frame after loading takes about 430 ms
instead of 105 ms (hardware decoder start), and a Fast scrub seek lands on a
keyframe up to 0.25 s away, so only the Accurate seek on release is
frame-exact (it is, on the frame-code fixtures, in every position of the
GOP). The "MJPEG is all-intra" caveat for `KEY_UNIT` scrubbing below no
longer holds for new proxies.

### Frames into egui
The current path:
1. `appsink` (RGBA, `sync=true`, QoS on).
2. The latest frame is held behind a mutex.
3. `ctx.request_repaint()`.
4. `TextureHandle::set`.

The copy is not a bottleneck: appsink to texture upload takes 0.5–0.9 ms per
960×540 frame. Zero-copy (CUDA or GL memory into wgpu) is not needed for
960×540 proxies. Revisit only if full-resolution preview is wanted.

The display interval was 16.7 ms at p50 in the full run. In earlier runs
the window sat on the 100 Hz monitor and the interval was about 19 ms,
because 60 fps content there lands on alternating 10 ms and 20 ms vsyncs.
That is inherent to the monitor, not the engine.

### GES proxies vs our own
We manage proxies ourselves:
- Generate an MJPEG proxy with one WAV per audio stream.
- Build the preview timeline from the proxies.
- Build the render timeline from the originals for video and from the same
  WAVs for audio.

This also sidesteps GES's lack of per-stream selection in multi-audio
files: GES never sees a multi-audio file. The GES proxy API
(`ges_asset_set_proxy`) adds nothing we need and couples the project model
to GES assets.

### Rebuild vs incremental timeline sync (open in the architecture brief)
Use **incremental sync**. On a 300-clip timeline (900 GES clips):

| Operation | Time to new frame |
|---|---|
| Full rebuild | ≈ 720 ms (build ≈ 470 ms) |
| Incremental trim | ≈ 10 ms p50, 19 ms max |

Even the 2-clip timeline takes 280–380 ms to rebuild. `vodsmith-engine`
should diff `EditCommand`s into GES operations and keep a full rebuild only
for project load.

### GES bugs and gotchas hit, with workarounds
1. **`UriClipAsset::request_sync` deadlocks** if the calling thread has
   pushed its own thread-default `MainContext`. The discoverer dispatches to
   that context while the caller is blocked on it.
   - Workaround: run the engine thread on the global default context and
     drain it in the command loop.
2. **Render stalls silently with 4:2:2 sources at 1440p.** The GES smart
   mixer's `videoconvert` fails to negotiate YUY2 at 2560×1440 and the
   pipeline just stops.
   - Workaround: pin the track restriction caps to `format=I420` (NV12 also
     works).
3. **AAC encoder delay is not written to MP4.** With `fdkaacenc` or
   `avenc_aac` through GStreamer, audio ends up 42.6 ms late; with `faac`,
   18.6 ms late. `qtmux` writes no priming edit list.
   - Workaround: GES renders H.264 + PCM to `.mov`, then
     `ffmpeg -c:v copy -c:a aac` writes the MP4 with a correct edit list.
     This adds about 25–55 s per 10 minutes.
   - Measured with ffmpeg as ground truth over 599 beeps: audio offset
     0.02 ms (1 sample).
4. **GStreamer itself ignores AAC priming edit lists on read.** Decoding our
   own ffmpeg-made MP4 with `qtdemux ! avdec_aac` shows audio exactly 1024
   samples (21.3 ms) late, while ffmpeg reads it correctly. It also reports
   video PTS starting at +200 ms.
   - This only matters if VODsmith ever re-imports its own exports. Note it
     for the ingest path: the probe should report container start offsets.
5. **One extra frame at the end of a render.** The output has 36,001
   frames for a 36,000-frame timeline; the extra one repeats the last frame.
   - Fix by setting the render duration to the timeline duration exactly
     (or by trimming in the remux).
6. **Cross-clip seeks cost about 55–107 ms.** `nlecomposition` tears down and
   rebuilds the decode stack for the new clip. Seeks within a clip take
   3–4 ms. This is within budget, but it is what limits fast scrubbing
   across many cuts (see criterion 3).

## Caveats carried into the plan
- **Re-run criterion 7 on a slower editing machine** with the spike's
  `render` command (synthetic and real). Both 4080 Super results have
  enough margin (1.66× and 3.5×) that a failure is unlikely, but CPU DNxHR
  decode is the bottleneck and that machine's CPU is what matters.
- **Scrub policy for heavily cut timelines.** While dragging fast, seek with
  `KEY_UNIT`/`SNAP` (MJPEG is all-intra, so that is still frame-exact),
  reuse the last frame when the target hasn't changed clip, and show
  filmstrip thumbnails from the analysis cache under the cursor. This is
  UI work for the editor.
- **Install GES as a system package** (`sudo pacman -S gst-editing-services`)
  and add it to the README's dependencies. The spike ran against the signed
  Arch package unpacked into a temporary prefix.
- **Render needs `ffmpeg` at runtime** for the AAC step (already a
  dependency for analysis).

## Fallback (not recommended, documented as the brief asks)
If GES had failed, the fallback design would be:
- **Decode:** `ffmpeg-next` with NVDEC for HEVC/H.264 and CPU for
  DNxHR/MJPEG, decoding into wgpu textures.
- **Audio:** `cpal` output with our own mixer (per-lane mute and gain).
- **Sync:** an audio-driven master clock.
- **Editing:** our own segment scheduler for cuts, with preroll of the next
  clip.
- **Render:** an ffmpeg filtergraph (concat/trim/amix) fed to `h264_nvenc`.

Extra effort compared with GES is estimated at **6–10 weeks** for one
developer:
- Clock, A/V sync and seek/preroll: 2–3 weeks.
- Clip scheduler and gapless cuts: 1–2 weeks.
- Mixer: 1 week.
- Render graph: 1–2 weeks.
- Hardening: 1–2 weeks.

It would also make us responsible for the class of bugs GES already solves:
gapless transitions, QoS and accurate seeking.
