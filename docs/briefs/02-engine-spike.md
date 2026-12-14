# 02 – Engine spike brief (go/no-go)

## Purpose
Prove that GStreamer Editing Services, driven from Rust and displayed in egui,
can deliver editor-grade preview on my hardware before anything else is built.
This was throwaway code outside the workspace (since removed; results in
`docs/decisions/0003-engine-spike-results.md`).

## Scope
- Load 2–3 real clips (DNxHR HQ .mov, 1080p60 and 1440p60, with 2+ audio
  tracks) onto a GES timeline with one video layer and two audio tracks.
- Put two clips back to back with a cut between them, and trim one.
- Play the timeline in an egui window with synced audio.
- Scrub by dragging a slider; seek by clicking.
- Generate and use proxies for preview; render the final output from the
  originals with NVENC.

## Acceptance criteria (measure and report each)
1. Playback at 60 fps from proxies with no visible stutter for 5 minutes;
   report dropped frames.
2. Seek latency (click to new frame shown) under 150 ms from proxies.
3. Continuous scrubbing shows updated frames at least 15 times per second.
4. A/V sync stays within ±1 frame after 10 minutes of playback.
5. Cut point between two clips plays without a gap or audio pop.
6. Editing the timeline (trim or move a clip) while paused updates the
   preview frame in under 300 ms.
7. Render of a 10-minute timeline with NVENC H.264 completes faster than
   real time on the editing machine, and output matches the preview cut points.
8. Both mic and game audio tracks are independently mutable and have
   independent volume.

## Things to investigate and report
- Which GStreamer elements are used (decoders, `nvcodec` encoders/decoders,
  sinks) and which packages provide them on CachyOS.
- How frames get into egui (appsink copy to `egui::TextureHandle` first;
  note whether a zero-copy GL/wgpu path looks feasible later).
- GES proxy support vs managing proxies ourselves.
- Any GES bugs, crashes or missing features hit, with workarounds.

## Fallback
If criteria 1–6 can't be met reasonably, document the fallback design:
`ffmpeg-next` decoding (NVDEC where possible) → wgpu textures, `cpal` audio,
own sync clock, own compositor, and render via ffmpeg filtergraph/NVENC.
Estimate the extra effort.
