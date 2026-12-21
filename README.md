# VODsmith

VODsmith is a Linux desktop video editor for gameplay videos, built so that you
and an AI agent can edit the same project at the same time. It is written in
Rust, plays and renders through GStreamer Editing Services, and draws its UI
with egui.

Most of the time spent editing a long gameplay recording goes into finding and
cutting dead time: loading screens, long runs, AFK breaks, filler talk.
VODsmith analyses the recording (silence, on-screen activity, game log events
and, optionally, a transcript) and proposes cuts for you to review, either on
its own or through an agent connected over MCP. Every edit, yours or the
agent's, is undoable.

One program, `vodsmith`, does three jobs:

- with no arguments it opens the **editor**;
- its **subcommands** (`vodsmith status`, `vodsmith cut ...`) are a CLI over
  the same project;
- `vodsmith mcp` and a local HTTP API let an **AI agent** edit the project you
  have open, live.

**New here? Read the [user guide](docs/guide.md)**: install, first project,
keys, analysis, export, agent and CLI reference.

> Status: VODsmith is young and Linux-only. It is used for real videos, but
> expect rough edges, and expect the project file format to keep changing.

## Screenshots

![The editor: a 1.5-hour recording with 16 proposed dead-air cuts (hatched), per-track waveforms, the transcript and the rough-cut panel](docs/screenshots/01-editor.jpg)

![A series page: title ideas, YouTube stats per episode and the episode list](docs/screenshots/02-series.png)

![The library: channel stats, views by series, series and outros](docs/screenshots/03-library.png)

## Features

- **Timeline editing**: multitrack video, overlay and audio tracks; split,
  trim, ripple delete, slip, move, link/unlink; markers and chapters;
  unlimited undo that survives restarts.
- **Smooth preview** from automatically built proxies, with waveforms and
  frame-accurate seeking.
- **Multi-stream audio**: each audio stream of an OBS recording (mic, game,
  music, Discord, ...) on its own track with mute, solo and gain.
- **Analysis**: silence and activity detection, dead-air scoring, a rough-cut
  generator that proposes cuts for review, sound cue detection, and optional
  speech transcription (whisper.cpp) with text-based editing.
- **Finishing**: dissolves and fades, titles and styled text, image overlays,
  censor boxes, punch-in zoom, speed changes, basic colour, J/L cuts,
  auto-ducking, voice cleanup and gain presets.
- **Export**: H.264/HEVC presets with NVENC or a CPU encoder, loudness
  normalisation, YouTube chapters, a description draft, SRT captions and
  thumbnail candidates; a render queue for several videos.
- **YouTube workflow**: series and episodes in a library, thumbnail templates
  (drawn natively or exported to Krita), 9:16 Shorts with a keyframed crop,
  member credit-roll outros, and uploads through the YouTube Data API to one
  channel or several (with your own Google OAuth client; see
  [Setting up](docs/guide.md#setting-up-your-own-google-cloud-project)).
- **Agent integration**: an MCP server (stdio and Streamable HTTP) and a CLI
  with `--json` output over the same edit commands, so an agent such as
  Claude Code can read the timeline and transcript, propose cuts and edit
  while you watch.

## Install (AppImage)

Each release on the [releases page](https://github.com/hammackj/vodsmith/releases)
has an AppImage for x86-64 Linux. It carries its own GStreamer 1.28.9,
ffmpeg and frei0r, so the distribution's GStreamer does not matter. It
needs glibc 2.39 or newer (Ubuntu 24.04, Fedora 40, current Arch), and uses
the host's NVIDIA or VA-API drivers for hardware encoding when there are
some. There are two:

- `VODsmith-<version>-x86_64.AppImage` transcribes on the CPU.
- `VODsmith-<version>-x86_64-cuda.AppImage` transcribes on an NVIDIA GPU
  (RTX 20 series or newer). It needs the NVIDIA driver and the CUDA 13
  runtime and cuBLAS (`cuda` on Arch, `cuda-cudart-13-x` and
  `libcublas-13-x` from NVIDIA's repository elsewhere).

Each updates to the newest release of the same kind.

```sh
scripts/install-appimage.sh         # or download one, chmod +x and run it
scripts/install-appimage.sh --cuda  # the cuda AppImage
```

The script installs `~/Applications/VODsmith.AppImage` with a menu entry.
The app then checks for a new release once a day and installs it in the
background; it is used from the next start (Settings has the switch, and
`vodsmith update` does the same from a terminal). AppImageUpdate works too.

## Build requirements

- Linux (developed on Arch-based CachyOS; other distributions should work
  with the equivalent packages).
- Rust 1.96 or newer, edition 2024 (1.96 is the oldest that builds the
  locked dependencies, and CI checks it). `rust-toolchain.toml` picks the
  stable channel for you when you use rustup.
- GStreamer 1.28 or newer with **GStreamer Editing Services**, the base,
  good, bad and ugly plugin sets, and gst-libav. CI tests the newest 1.28
  release on Arch. Use 1.28.9 or newer: 1.28.2 (Ubuntu 26.04) loses audio
  after some edits. VODsmith builds against 1.24, but its engine does not
  work right there (#47).
- `ffmpeg` (exports write their AAC audio with it; test fixtures use it).
- A C compiler and `pkg-config` (SQLite is bundled and built from source).

Optional:

- `cmake` for transcription builds (compiles whisper.cpp), and the CUDA
  toolkit for GPU transcription.
- An NVIDIA GPU and driver (`libnvidia-encode`, `libnvcuvid`) for NVENC
  export and hardware decoding. Without one, VODsmith falls back to the CPU.
- Krita (`kritarunner`) for the Krita thumbnail route; native thumbnail
  templates need nothing extra.
- `notify-send` for desktop notifications when an export ends.

Arch / CachyOS:

```sh
sudo pacman -S gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad \
  gst-plugins-ugly gst-libav gst-editing-services frei0r-plugins ffmpeg
sudo pacman -S cmake          # only for transcription builds
sudo pacman -S cuda           # only for GPU transcription
```

Debian / Ubuntu package names (the release must ship GStreamer 1.28.9 or
newer; Ubuntu 26.04's 1.28.2 loses audio after some edits, and 24.04's 1.24
builds but does not work, see #47):

```sh
sudo apt install build-essential pkg-config libgstreamer1.0-dev \
  libgstreamer-plugins-base1.0-dev libges-1.0-dev gstreamer1.0-plugins-base \
  gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly \
  gstreamer1.0-libav frei0r-plugins ffmpeg
```

## Build and run

```sh
git clone https://github.com/hammackj/vodsmith.git
cd vodsmith
cargo build --release
target/release/vodsmith                     # opens the editor
target/release/vodsmith --help              # the CLI
```

To check a change the way CI does (format, clippy with warnings denied,
tests):

```sh
scripts/gen-fixtures.sh   # once: small synthetic test clips in target/fixtures
scripts/check.sh
```

### Desktop launcher

```sh
cargo build --release              # with any features you want
scripts/install-desktop.sh         # icon, app menu entry and desktop link
```

The launcher runs `target/release/vodsmith` from this checkout, so a new
release build updates it.

## Optional cargo features

All optional features are on the `vodsmith-app` crate and **off by default**,
so a plain checkout builds without extra tools or extra dependencies. Features
combine: `--features transcribe-cuda,nox`.

| Feature | What it adds | Needs |
|---|---|---|
| `transcribe` | Speech transcription with whisper.cpp on the CPU | `cmake` |
| `transcribe-cuda` | The same on an NVIDIA GPU | `cmake`, CUDA toolkit |
| `nox` | Keeps a card per video up to date on a self-hosted Nox board ([guide](docs/guide.md#nox-board-optional)) | a Nox server |
| `eq-logs` | EverQuest / EverQuest Legends game log import (fights, deaths, loot, level-ups on the timeline) | network access on the first build, to fetch [Norrlog](https://github.com/hammackj/norrlog) (see below) |

### Transcription

```sh
cargo build --release --features transcribe
# GPU: set your GPU's compute capability without the dot (8.6 -> 86)
CMAKE_CUDA_ARCHITECTURES="86" cargo build --release --features transcribe-cuda
vodsmith models download medium.en          # once; small.en is the CPU fallback
```

`nvidia-smi --query-gpu=compute_cap --format=csv` prints the compute
capability; separate several with `;`. Changing it does not rebuild
whisper.cpp by itself: run `cargo clean --release -p whisper-rs-sys` first.
If nvcc rejects the system gcc as too new, set `CMAKE_CUDA_HOST_COMPILER` to
a supported one (for example `gcc14`). Without the feature, the editor still
shows transcripts already in a project's cache. Measurements and model
choice: [`docs/decisions/0004-whisper.md`](docs/decisions/0004-whisper.md).

### EverQuest game logs

The `eq-logs` feature turns on attaching EverQuest or EverQuest Legends logs:

```sh
cargo build --release --features eq-logs
```

The logs are parsed by `norrlog-core`, the library of
[Norrlog](https://github.com/hammackj/norrlog) (MIT), a git dependency pinned
to a commit in `crates/vodsmith-media/Cargo.toml`. Cargo fetches it on the
first build with the feature; after that `--offline` works. Without the
feature the editor still shows the events of a log already attached to a
project, but offers no import.

## Quickstart

```sh
vodsmith new ~/videos/my-first-video          # 2560x1440 @ 60 fps by default
vodsmith -p ~/videos/my-first-video           # open it in the editor
```

Add recordings from the Media panel (or drop files on it, or run
`vodsmith add FILE`). VODsmith builds proxies and waveforms in the background
and puts each audio stream on its own track. From there, generate a rough cut
(`vodsmith roughcut`, or from the editor), review the suggested cuts, and
render with **Export** in the top bar. The [user guide](docs/guide.md) walks
through all of it.

## Connecting an AI agent (MCP)

An agent edits the project you have open in the editor; its changes appear
live and each request is one undo step ("Undo last agent group"). It can read
the timeline, transcript, game events and suggested cuts, propose cuts for you
to review, and edit (split, trim, ripple delete, titles, chapters, metadata,
effects, shorts, thumbnails, the render queue and more). The full tool list
is in the [guide](docs/guide.md#6-ai-agent).

**Claude Code (stdio)**: register VODsmith once, with the project directory
(the one containing `project.vodsmith.json`):

```sh
claude mcp add vodsmith -- /path/to/vodsmith mcp -p /path/to/project
```

or, for any MCP client, in its configuration (e.g. `.mcp.json`):

```json
{
  "mcpServers": {
    "vodsmith": {
      "command": "/path/to/vodsmith",
      "args": ["mcp", "-p", "/path/to/project"]
    }
  }
}
```

The editor's "Connect an agent" dialog shows the exact command for Claude
Code and the entry for Claude Desktop. `vodsmith mcp` finds the running editor
through `.vodsmith/lock` and `.vodsmith/api-token` and forwards every call to
it. With no editor running it opens the project itself, so you cannot also
open it in the editor until the agent disconnects.

**Streamable HTTP**: while the editor is open it serves MCP at
`http://127.0.0.1:<port>/mcp` (port in `.vodsmith/lock`), with the token from
`.vodsmith/api-token` as `Authorization: Bearer <token>`. The port and token
change every time the editor starts, so prefer stdio.

The token file is readable by you only and grants edit access while the
editor runs: do not share, sync or commit a project's `.vodsmith/` folder.

## Documentation

- [User guide](docs/guide.md): everything a user needs, from install to the
  CLI reference.
- [Design briefs](docs/briefs/): the product and architecture briefs the
  editor was built from.
- [Decision records](docs/decisions/): engine spike results, transcription
  measurements and other trade-offs.
- [Contributing](CONTRIBUTING.md): code layout, conventions and checks.

## Contributing

Contributions are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) and
the [Code of Conduct](CODE_OF_CONDUCT.md). Report security issues as described
in [SECURITY.md](SECURITY.md).

## Claude-assisted development

Much of VODsmith was developed with the help of Anthropic's Claude (through
Claude Code) as a coding assistant. The maintainer directs the work, reviews
and tests the changes, and decides what is merged. Contributions are welcome
whether or not you use AI tools; either way, you are responsible for what you
submit.

## License

VODsmith is released under the [MIT License](LICENSE). Bundled fonts and other
third-party material are listed in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
