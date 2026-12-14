# Contributing to VODsmith

Thanks for your interest in VODsmith. Bug reports, fixes, documentation and
new features are all welcome. This file covers how the code is laid out, the
conventions it follows and what a change needs before it can be merged.

By taking part you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md).
Security problems go through [SECURITY.md](SECURITY.md), not public issues.

## Before you start

- For anything bigger than a small fix, open an issue first and describe what
  you want to change, so the design can be agreed before you write the code.
- Read the design briefs in `docs/briefs/` and the decision records in
  `docs/decisions/` before changing the architecture. If your change
  contradicts a brief, say so in the issue rather than quietly picking one.
- Keep each pull request to one focused change. Note follow-up ideas in the
  pull request or a new issue instead of widening the scope.

## Setting up

You need a stable Rust toolchain (`rust-toolchain.toml` pins the channel and
the `rustfmt` and `clippy` components), and the system libraries listed in
the [README](README.md#build-requirements): GStreamer with GStreamer Editing
Services, and ffmpeg. Optional features (transcription, CUDA, Nox, EverQuest
logs) are described there too; you do not need them to work on most of the
code.

Many tests use small synthetic media clips. Generate them once (they go to
`target/fixtures/`):

```sh
scripts/gen-fixtures.sh
```

Tests that need fixtures, ffmpeg, an NVENC encoder or Krita print
`skipping: ...` and pass when those are missing, so the suite runs on a
machine without a GPU.

## Workspace layout

```
crates/
  vodsmith-core/     timeline model, edit commands, undo journal, project I/O
  vodsmith-media/    probing, proxies, waveforms, transcripts, silence/scene detection, log import
  vodsmith-engine/   GStreamer Editing Services wrapper: preview playback and final render
  vodsmith-api/      local HTTP API and MCP server over the live project
  vodsmith-app/      egui editor and CLI (binary: `vodsmith`)
docs/guide.md       user guide
docs/briefs/        design briefs (read before changing architecture)
docs/decisions/     decision records: spikes, measurements, trade-offs
scripts/            check, fixture and desktop-install scripts
```

There is one binary, `vodsmith`: with no arguments it opens the editor;
subcommands (`vodsmith status`, `vodsmith timeline`, `vodsmith cut ...`) are the
CLI.

## Conventions

- `vodsmith-core` must not depend on GStreamer, egui, axum or tokio. It is the
  engine-independent project model.
- Every change to a project goes through an `EditCommand`. The UI, the API
  and the agent never mutate the project directly. Each command records its
  author (`user` or `agent`).
- Errors: `thiserror` in library crates, `anyhow` only in the binary.
- Logging: `tracing`.
- Time is stored as integer nanoseconds (`i64`), never floats. Frame-accurate
  conversions live in one module in `vodsmith-core` (`time`).
- Project file writes are atomic (write a temp file, fsync, rename).
- No `unsafe` outside `vodsmith-engine`, and there only with a comment
  explaining why it is sound. The workspace lints deny `unsafe` elsewhere.
- Format with `rustfmt` (default settings) and keep `clippy` clean with
  warnings denied.

## Tests

- Every `EditCommand` gets unit tests: apply, then undo, and check the
  project round-trips.
- Engine and UI code get smoke tests where practical (the UI tests use
  `egui_kittest`).
- Tests must not touch your real configuration, library, cache or desktop.
  The test helpers already point VODsmith's config, cache and runtime folders
  at temporary directories and set `VODSMITH_NO_DESKTOP`; use them in new
  tests. To be extra safe when running the whole suite, you can give it a
  throwaway environment:

  ```sh
  bash -c 'T=$(mktemp -d); mkdir -p $T/cfg $T/cl $T/lib $T/run $T/cache; chmod 700 $T/run
    export XDG_CONFIG_HOME=$T/cfg VODSMITH_CONFIG_DIR=$T/cl VODSMITH_LIBRARY_DIR=$T/lib \
           XDG_RUNTIME_DIR=$T/run XDG_CACHE_HOME=$T/cache
    cargo test --workspace'
  ```

- A change behind a cargo feature (`transcribe`, `nox`, `eq-logs`) should
  also build and pass its tests with that feature enabled, for example
  `cargo test --workspace --features vodsmith-app/eq-logs`. The `eq-logs`
  tests (the log adapter in `vodsmith-media/src/eqlogs.rs`,
  `vodsmith-app/tests/cli_logs.rs`) use the real parser, Norrlog, so the
  first build with the feature needs network access to fetch it. Test log
  lines are synthetic, with neutral character names (`Testchar`); never
  paste lines from a real game log.

## Debug hooks (`dev-hooks`)

The editor reads a few `VODSMITH_DEV_*` environment variables that let a run
be checked without a mouse: open a project (`VODSMITH_DEV_PROJECT=<dir>`), set
the window size (`VODSMITH_DEV_WINDOW=1600x900`), start playback
(`VODSMITH_DEV_AUTOPLAY=1`), play a timed script of transport actions and
edits (`VODSMITH_DEV_SCRIPT`, e.g. `2:play,4:split,6:undo`), inject pointer gestures
(`VODSMITH_DEV_MOUSE`, e.g. `9:drag=300,700,420,700:alt;12:click=100,200`)
and save screenshots (`VODSMITH_DEV_SHOT=<dir>` with
`VODSMITH_DEV_SHOT_AT=2,5`, seconds after load). The full list and formats
are in `crates/vodsmith-app/src/ui/app/dev.rs` and the `dev_var` calls.

They exist in debug builds only. A release build ignores them unless it is
built with the `dev-hooks` feature (`cargo build --release --features
dev-hooks`), which is meant for checking release-build behaviour; do not
ship a build with it, since the hooks edit projects without the user.

## Checks before a pull request

```sh
scripts/check.sh
```

runs the three checks CI runs:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

All three must pass. CI also runs [`cargo deny`](https://github.com/EmbarkStudios/cargo-deny)
against `deny.toml` (licenses, advisories, banned and unknown sources), so a
new dependency needs a license on the allowlist there.

## Commits and pull requests

- Write commit messages in the imperative ("Add a dissolve transition"), with
  a short summary line and, where useful, a body explaining why.
- Update `docs/guide.md` when you change something a user sees (UI, CLI,
  MCP tools, settings), and the README when you change build requirements
  or features.
- You may use AI coding tools. Whatever tools you use, you are responsible
  for what you submit: you must understand it, have tested it, and have the
  right to contribute it under the project's MIT license.

## License

By contributing you agree that your contributions are licensed under the
[MIT License](LICENSE), the same as the rest of VODsmith.
