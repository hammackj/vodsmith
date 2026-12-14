# Third-party notices

VODsmith's own code is released under the [MIT License](LICENSE). The
repository also bundles the following third-party material, which keeps its
own license.

## Fonts

The editor UI embeds these fonts (`crates/vodsmith-app/assets/fonts/`). Both
are licensed under the SIL Open Font License, Version 1.1; the full license
text is next to each font.

| Files | Font | Copyright | License |
|---|---|---|---|
| `Inter-Regular.ttf`, `Inter-SemiBold.ttf` | [Inter](https://github.com/rsms/inter) | Copyright (c) 2016 The Inter Project Authors | SIL OFL 1.1 (`Inter-OFL.txt`) |
| `JetBrainsMono-Regular.ttf` | [JetBrains Mono](https://github.com/JetBrains/JetBrainsMono) | Copyright 2020 The JetBrains Mono Project Authors | SIL OFL 1.1 (`JetBrainsMono-OFL.txt`) |

## Images

| Files | Origin | License |
|---|---|---|
| `crates/vodsmith-app/assets/icon/vodsmith.svg`, `vodsmith-256.png` | The VODsmith application icon, made for this project | MIT, as the rest of VODsmith |

## Compiled into the binary

- **egui's default fonts** (the `epaint_default_fonts` crate, through
  eframe's `default_fonts` feature) are embedded as fallbacks. That crate is
  licensed `(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0`; its font
  files carry the SIL Open Font License and the Ubuntu Font Licence.
- The Rust crates VODsmith links are under their own licenses (see below).
  A binary distribution should ship their license texts, for example
  generated with `cargo about`.

## Not bundled

These are used by VODsmith but not included in the repository or the binary:

- **Rust crates** are fetched by cargo; each keeps its own license. The
  accepted licenses are listed in `deny.toml` and checked with `cargo deny`.
- **System libraries and tools** (GStreamer and its plugins, GStreamer
  Editing Services, ffmpeg, optionally Krita, CUDA and the NVIDIA driver)
  are installed separately and are under their own licenses.
- **whisper.cpp** is compiled into transcription builds by the `whisper-rs`
  crate (MIT). The **Whisper models** are downloaded on request with
  `vodsmith models download` from the `ggerganov/whisper.cpp` repository on
  Hugging Face (MIT).
- **Fonts, logos, music and footage** you add to a series or outro stay your
  own files; VODsmith only copies them into your library.
