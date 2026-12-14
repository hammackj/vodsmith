# 0002 – Step 2: engine spike plan

Implements `docs/briefs/02-engine-spike.md` in a throwaway, standalone
Cargo package outside the workspace. The spike code has since been removed
from the repository; what it proved was ported into `vodsmith-engine` and
`vodsmith-media`, and the results are in `0003-engine-spike-results.md`.

## Test media
No long real footage is available on the capture machine, so the spike uses
synthetic DNxHR HQ clips made by a generator script (today's equivalent for
tests is `scripts/gen-fixtures.sh`):

| clip | format | length | frame-code base | game tone |
|------|--------|--------|-----------------|-----------|
| A | 2560×1440p60 DNxHR HQ, 3× PCM 24-bit (Mix, Game, Voice) | 330 s | 100000 | 220 Hz |
| B | 1920×1080p60 DNxHR HQ, same audio layout | 330 s | 300000 | 330 Hz |
| C | 2560×1440p60 DNxHR HQ, same audio layout | 120 s | 500000 | 440 Hz |

Every frame carries a 20-bit binary frame code (top-left strip), so any
displayed or rendered frame can be mapped back to its exact source frame.
The Voice track has a 50 ms 1 kHz beep at every whole second, the instant of
frames whose code is a multiple of 60 from the base. Two real 15–20 s OBS
HEVC recordings (5 AAC tracks: Mix, Music, Game, Voice, Discord) are used to
check direct HEVC ingest (Q17).

DNxHR decode cost is roughly content-independent (intra-only, fixed bitrate
class), so synthetic content is a fair load for decode; it is lighter than
real gameplay for the proxy encoder.

## Crate layout (spike)
```
scripts/gen-media.sh   synthetic media
src/main.rs            CLI: proxy | ui | bench | render | verify
src/proxy.rs           proxy + per-stream audio extraction (GStreamer)
src/spec.rs            plain-Rust timeline spec (clips, tracks) – stands in for vodsmith-core
src/engine.rs          GES timeline build/sync, pipeline, engine thread + command channel
src/sinks.rs           appsink video bin, probed audio sink bin
src/codes.rs           frame-code reader, beep-onset detector, Goertzel
src/app.rs             egui window: preview, scrub slider, transport, mixer, bench driver
src/bench.rs           automated measurements → results JSON
src/render.rs          render via GES + verification decode
```

## GStreamer / GES design
- **Proxies (managed by us, not GES proxies).** One GStreamer pipeline per
  source: `filesrc ! decodebin` → video branch `videoconvertscale !
  960×540 ! jpegenc quality=85 ! qtmux` (MJPEG, all-intra) and one branch per
  audio stream `audioconvert ! wavenc` (lossless). Alternative proxy codec
  for comparison: `nvh264enc gop-size=1` (H.264 all-intra).
- **Audio streams as separate assets.** The extracted per-stream WAVs are
  used for both preview and render, so GES never has to choose a stream
  from a multi-audio file (risk 1). Render takes video from the original
  `.mov` added with track type VIDEO only.
- **Timeline.** One GES video track, one audio track. Layer 0 = V1, layer 1
  = A1 mic, layer 2 = A2 game. Mute = `Layer::set_active_for_tracks(false,
  [audio])`; volume = the `volume` child property of each clip's audio
  source. Preview video restriction caps 960×540@60; render caps = project
  resolution (2560×1440@60).
- **Frames → egui.** `ges::Pipeline` preview video sink = bin
  `videoconvert ! video/x-raw,format=RGBA ! appsink` (sync=true). The
  appsink callback reads the frame code, stores the latest frame in an
  `Arc<Mutex<_>>` and calls `ctx.request_repaint()`; the UI uploads with
  `TextureHandle::set`. 960×540 RGBA = 2 MB/frame, 124 MB/s at 60 fps.
  Zero-copy (GL/CUDA memory → wgpu) noted as a later investigation only.
- **Audio out.** `audioconvert ! F32LE ! pulsesink` (PipeWire's Pulse
  server), with a buffer pad probe that converts samples to running time.
  Benchmarks route to a temporary null sink so they don't play beeps.
- **Engine thread.** GES objects live on one thread running a GLib main
  loop; the UI sends commands over a channel.
- **Seeking.** `FLUSH | ACCURATE`; while scrubbing, at most one seek in
  flight, always to the latest requested position.
- **Render.** `ges::Pipeline` in render mode with an `EncodingContainerProfile`
  (MP4, H.264 + AAC). nvh264enc (rank primary+1) outranks x264enc (primary),
  so encodebin selects NVENC; the spike asserts which encoder was used.

## Measurements (all automated by `bench`, results to JSON)
1. **Playback**: 5 min from proxies. Dropped frames = expected frame codes
   missing at the appsink + QoS drops; also UI-presented frame count and
   paint interval histogram.
2. **Seek latency**: 100 random frame-aligned seeks while paused; time from
   seek call to the UI uploading the frame with the expected code.
   p50/p95/max.
3. **Scrub rate**: simulated slider drag (10 s of timeline per second, for
   10 s); distinct correct frames presented per second.
4. **A/V sync**: 10 min playback, game layer muted; running time of each
   beep onset at the audio sink vs running time of the matching frame at
   the appsink; report drift over time and max |Δ| in frames.
5. **Cut point**: across each cut, video frame codes must step from the
   last frame of A to the first frame of B with exact 1/60 s PTS steps;
   audio checked for timestamp holes, runs of silence and sample jumps.
6. **Edit while paused**: 20 alternating trims (A in-point ±30 frames) and
   moves (B ±30 frames); time from edit to the UI showing the expected new
   frame. Also measures full rebuild of a 300-clip timeline vs incremental
   sync, to decide Q-arch "rebuild vs incremental".
7. **Render**: 10 min timeline (A 10–310 s + B 15–315 s) from originals with
   NVENC H.264; wall-clock vs real time; every output frame decoded and its
   code compared to the expected mapping (same mapping checked in preview).
   Measured on an RTX 4080 Super; to be rerun on a slower editing machine
   for the official number.
8. **Mute/volume**: Goertzel amplitude of 1 kHz (mic) and the game tone at
   the sink under: both on, mic muted, game muted, mic at 0.5.

Also reported: HEVC (OBS) ingest, MJPEG decoder choice (jpegdec vs
nvjpegdec), MJPEG vs H.264-intra proxy seek latency, any GES bugs hit.

## System packages (CachyOS / Arch)
Already present: `gstreamer gst-plugins-base gst-plugins-good
gst-plugins-bad gst-plugins-ugly gst-libav gst-plugin-pipewire ffmpeg`
(nvcodec lives in `gst-plugins-bad`; needs the NVIDIA driver's
`libnvidia-encode`/`libnvcuvid`).
Missing: `gst-editing-services` (`sudo pacman -S gst-editing-services`).

## Rust crates
`gstreamer`, `gstreamer-app`, `gstreamer-video`, `gstreamer-audio`,
`gstreamer-pbutils`, `gstreamer-editing-services` (all 0.25.x), `eframe`
0.37 (wgpu backend), `anyhow`, `serde`/`serde_json`.
