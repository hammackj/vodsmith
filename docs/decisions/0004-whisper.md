# 0004 – Whisper integration check and model choice

Spike: a standalone crate outside the workspace, since removed from the
repository. Implementation: `vodsmith-media` `transcribe.rs` (feature
`whisper`).

**Recommendation: `whisper-rs` 0.16 with `medium.en` as the default model.**
CUDA could not be measured on this machine (toolkit not installed, see below),
so the GPU numbers and the final "GPU makes `large-v3-turbo` the better default"
question are open. Everything else is verified.

## Setup
- Machine: Ryzen 9 3950X (16C/32T), RTX 4080 Super, CachyOS. whisper-rs 0.16.0
  (whisper-rs-sys 0.15.0, bundled whisper.cpp), release build.
- Audio: the Voice track of an 18-minute OBS gameplay recording (OBS stream 4 = proxy
  `audio_3.wav`, 48 kHz stereo S24LE) resampled to 16 kHz mono. Test clip:
  600 s starting at 60 s of the recording (mostly narration over game audio
  bleed). Full track: 1088 s.
- Greedy decoding (`best_of` 1), `en`, token timestamps on, 16 threads.

## CUDA status
- `cuda` is **not installed** (`pacman -Q cuda` fails, no `nvcc`), and no
  sudo installs were made. All numbers below are **CPU only**.
- `cmake` is not installed either. whisper-rs-sys builds whisper.cpp with it.
  The spike used a user-space cmake from a Python venv. The vodsmith-media
  `whisper` feature is therefore **off by default**, so a fresh checkout and
  `scripts/check.sh` still build without cmake.
- What the user needs: `sudo pacman -S cmake cuda` (cuda pulls in `nvcc` and
  the runtime; `cudnn` is not needed). Then build with
  `cargo build --features vodsmith-media/whisper-cuda`. Notes:
  - Feature name is `cuda` on whisper-rs (`whisper-cuda` on vodsmith-media
    forwards to it). The build script searches `/opt/cuda/lib64` and
    `/usr/local/cuda/lib64`, so `cuda` from pacman (`/opt/cuda`) is found.
  - Set `CMAKE_CUDA_ARCHITECTURES` to the target GPUs, e.g. `"75;89;120"`
    (RTX 2080 Ti, RTX 4080 Super, RTX 5070).
    whisper-rs-sys forwards any `CMAKE_*` / `GGML_*` environment variable to
    cmake. Blackwell (sm_120) needs CUDA 12.8 or newer, which the Arch package
    provides. sm_120 itself is untested.
  - If nvcc rejects the system gcc as too new, point it at a supported host
    compiler with `CMAKE_CUDA_HOST_COMPILER` (or install `gcc14` and use that).
  - Vulkan would be the fallback (`vulkan` feature) but `vulkan-headers` is
    not installed either.
- At runtime `WhisperContextParameters::use_gpu(true)` is the default; without
  a GPU feature compiled in it silently runs on the CPU.

## Models
Downloaded from `https://huggingface.co/ggerganov/whisper.cpp/resolve/main/`
into `~/.local/share/vodsmith/models/` (SHA-256 is the LFS hash Hugging Face
reports, verified after download):

| Model | File size | SHA-256 |
|---|---|---|
| `tiny.en` | 77.7 MB | `921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f` |
| `small.en` | 487.6 MB | `c6138d6d58ecc8322097e0f987c32f1be8bb0a18532a3f88f734d1bbf9c41e5d` |
| `medium.en` | 1533.8 MB | `cc37e93478338ec7700281a7ac30a10128929eb8f427dda2e865faa8f6da4356` |
| `large-v3-turbo` | 1624.6 MB | `1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69` |

The registry (name, URL, size, checksum) lives in `vodsmith-media/src/models.rs`.

## Speed (CPU, 600 s clip, 16 threads)
| Model | Wall time | Realtime factor | 90 min of audio |
|---|---|---|---|
| `tiny.en` | 15.3 s | 39x | 2.3 min |
| `small.en` | 90.0 s | 6.7x | 13.5 min |
| `medium.en` | 267 s | 2.2x | 41 min |
| `large-v3-turbo` | 340 s | 1.8x | 50 min |

End to end through `TranscribeJob` on the full 1088 s proxy WAV (includes
reading and resampling, which is negligible): `tiny.en` 34.6 s (31x),
`small.en` 175.9 s (6.2x). Model load is 0.1 to 1.2 s.

GPU: **not measured.** VRAM: **not measured**; whisper.cpp's own README lists
about 2.1 GB for medium and about 3.9 GB for the large family, which fits an
11 GB 2080 Ti next to the proxy decode (the queue runs one Gpu job at a time).
These must be replaced with measured numbers once CUDA is installed:
re-run the spike with `--features cuda` (and without `--cpu`).

## Quality spot check
No ground-truth transcript exists, so three 30 s windows (120 s, 300 s, 480 s)
were compared by hand across the four models (`medium.en` as the reference,
spot-checked by ear).

- `tiny.en`: misses and mangles words in every window ("The reason for the
  cultus presence", dropped sentences). Not usable.
- `small.en`: good, with a few errors (it wrote "I just didn't" and "it can't"
  where medium has "We just didn't" and "I can't"). Usable as the CPU-only
  fallback.
- `medium.en`: the cleanest in all three windows, with punctuation and
  capitalisation, correct proper nouns ("Aline", "Wounds of Betrayal").
- `large-v3-turbo`: similar word accuracy but, with this decoding setup,
  emitted lowercase text with no punctuation, added filler ("uh") and its
  segments covered slightly less of each window. It is multilingual, which `medium.en` is not.

Word timestamps from `medium.en` are plausible and in order; a few tokens have
`t0 == t1`, which the code repairs. Frame-accurate alignment was not verified.

## Decision
- **Default model: `medium.en`.** English-only matches the content, it gave the
  best transcripts here, and on CPU it processes 90 minutes in about 41 minutes
  (the transcription job's acceptance number, +/-20%, on this CPU). With CUDA it should be
  several times faster than realtime.
- `small.en` is the documented fallback when no GPU backend is built.
- `large-v3-turbo` stays in the registry for non-English audio. Re-test it
  with CUDA (and with an initial prompt, which usually restores punctuation)
  before changing the default.

## Verified API usage (whisper-rs 0.16.0, read from the crate source)
```rust
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

whisper_rs::install_logging_hooks();            // needs feature tracing_backend
let mut cp = WhisperContextParameters::default();
cp.use_gpu(true);
let ctx = WhisperContext::new_with_params(path, cp)?;
let mut state = ctx.create_state()?;

let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
p.set_language(Some("en"));
p.set_n_threads(16);
p.set_token_timestamps(true);                   // per-token t0/t1
p.set_progress_callback_safe(move |pct: i32| { /* 0..=100 */ });
let abort: Box<dyn FnMut() -> bool> = Box::new(move || cancelled());
p.set_abort_callback_safe(abort);               // see bug below
state.full(p, &samples_f32_16k_mono)?;          // whole buffer; whisper windows it

let eot = ctx.token_eot();
for seg in state.as_iter() {
    // seg.start_timestamp() / end_timestamp(): centiseconds from sample 0
    for i in 0..seg.n_tokens() {
        let tok = seg.get_token(i).unwrap();
        let d = tok.token_data();               // d.id, d.t0, d.t1 (centiseconds)
        if d.id >= eot { continue; }            // special / timestamp tokens
        let text = tok.to_str_lossy()?;         // leading space = new word
        let prob = tok.token_probability();
    }
}
```
Per-word timestamps are built by grouping tokens (a token with a leading
space starts a word; `'ll`, punctuation and word pieces attach to the previous
word). Word probability is the product of its token probabilities.

### Gotchas
- **`set_abort_callback_safe` segfaults in 0.16.0** when given a plain closure:
  it stores a boxed `dyn FnMut` but its trampoline reads the pointer as the
  concrete closure type. Passing a `Box<dyn FnMut() -> bool>` (as above) makes
  both sides agree. Re-check on upgrade.
- Segment/word times are centiseconds relative to the first sample handed to
  `full`; add the asset offset and convert to integer nanoseconds.
- Callbacks must be `'static`, so `JobCtx` is now `Clone`.
- Setting `set_segment_callback_safe` cannot be combined with DTW timestamps;
  neither is used.

## Design consequences for the transcription job
- The job passes the whole 16 kHz buffer (90 min is about 345 MB of f32) to
  whisper, which slides its own 30 s windows with proper context carry-over.
  Manual 30 s chunking would lose context at every boundary. Progress and
  cancellation use whisper's callbacks (a cancel issued 4 s into a real run
  ended the job at 4.2 s).
- Resampling is pure Rust (`resample.rs`, windowed sinc, streaming).
- Silence is not skipped yet; a VAD pass (whisper-rs has `enable_vad`) or the
  silence artifact could skip dead air and cut time further. Follow-up.

## Update 2026-10-22: CUDA measured
CUDA 13.4 (pacman `cuda`), gcc 16 host compiler accepted as is, whisper-rs
`cuda` feature, `CMAKE_CUDA_ARCHITECTURES=89` for the spike (the app build
with `75;89;120` also compiles). RTX 4080 Super, same 600 s Voice clip,
greedy, 16 threads:

| Model | Run | Realtime factor | 90 min of audio | VRAM (peak over idle) |
|---|---|---|---|---|
| `tiny.en` | 2.8 s | 215x | 25 s | ~0.6 GB |
| `small.en` | 5.3 s | 114x | 47 s | ~1.1 GB |
| `medium.en` | 8.6 s | 70x | 77 s | ~2.3 GB |
| `large-v3-turbo` | 5.4 s | 110x | 49 s | ~2.4 GB |

Model load 0.4 to 1.4 s. `large-v3-turbo` is faster than `medium.en` on the
GPU but still emits lowercase text without punctuation with this decoding
setup, so **`medium.en` stays the default**. All models fit an 11 GB 2080 Ti;
its speed is not measured (expect roughly half the 4080 Super's).

An RTX 3080 Ti (sm_86, 12 GB) build uses
`CMAKE_CUDA_ARCHITECTURES="86;89;120"`; all models fit in 12 GB.
