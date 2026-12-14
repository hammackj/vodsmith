//! `vodsmith overlay add|edit`: still images over the picture.
//! The work is the API's `POST /v1/add_overlay` and
//! `POST /v1/edit_overlay`, so it is the same with the editor open (the
//! overlay shows up live, as one undo step) and without.

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use vodsmith_api::{
    AddOverlayParams, AuthorParam, EditOverlayParams, OverlayKeyParam, OverlayPresetParam,
};

use super::{Common, WriteOpts, live, print_json, report_written};

#[derive(Clone, Copy, ValueEnum)]
pub enum PresetArg {
    /// Small, faint, in a corner, for the whole episode.
    Watermark,
    /// Slides in from the side, holds, slides out.
    CornerCard,
    /// A corner card from a series image asset, bigger.
    SubscribeCard,
    /// A static image at --x/--y/--width/--opacity.
    Custom,
}

#[derive(Subcommand)]
pub enum OverlayCmd {
    /// Add an image overlay on an overlay track (a free one is used, or a new
    /// one is made). The image is an absolute path or the name of an image
    /// asset of the episode's series.
    Add(AddArgs),
    /// Change an overlay's image, place, opacity or position keys.
    Edit(EditArgs),
}

#[derive(Args)]
pub struct AddArgs {
    /// What to place.
    #[arg(value_enum)]
    pub preset: PresetArg,
    /// An absolute path to a PNG, JPEG or WebP file, or a series image asset
    /// name (`subscribe.png`).
    pub image: String,
    /// Overlay track (`t2`). Default: the first one that is free there.
    #[arg(long)]
    pub track: Option<String>,
    /// When it appears (`1:02:03.5`, `90s`). Default 0 for a watermark.
    #[arg(long, allow_hyphen_values = true)]
    pub start: Option<String>,
    /// When it disappears. Default: the end of the timeline for a watermark.
    #[arg(long, allow_hyphen_values = true, conflicts_with = "duration")]
    pub end: Option<String>,
    /// How long it stays (default 6s for the cards).
    #[arg(long, allow_hyphen_values = true)]
    pub duration: Option<String>,
    /// top-left, top-right, bottom-left or bottom-right.
    #[arg(long)]
    pub corner: Option<String>,
    /// Width as a fraction of the frame width (0.01 to 2).
    #[arg(long, allow_hyphen_values = true)]
    pub width: Option<f64>,
    /// 0 to 1 (default 0.35 for a watermark, else 1).
    #[arg(long, allow_hyphen_values = true)]
    pub opacity: Option<f64>,
    /// Left edge, a fraction of the frame width (replaces --corner).
    #[arg(long, allow_hyphen_values = true)]
    pub x: Option<f64>,
    /// Top edge, a fraction of the frame height.
    #[arg(long, allow_hyphen_values = true)]
    pub y: Option<f64>,
    /// How long a card takes to slide in, and out (default 0.5s).
    #[arg(long, allow_hyphen_values = true)]
    pub slide: Option<String>,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Args)]
pub struct EditArgs {
    /// The overlay clip (`c12`).
    pub clip: String,
    #[arg(long)]
    pub image: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub x: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    pub y: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    pub width: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    pub opacity: Option<f64>,
    /// A position key `TIME:X:Y:WIDTH`, TIME from the clip start, e.g.
    /// `1s:0.7:0.1:0.2`. Repeat for more; they replace the old keys.
    #[arg(
        long = "key",
        value_name = "TIME:X:Y:WIDTH",
        allow_hyphen_values = true
    )]
    pub keys: Vec<String>,
    /// Remove all position keys.
    #[arg(long, conflicts_with = "keys")]
    pub clear_keys: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

fn author(w: &WriteOpts) -> Option<AuthorParam> {
    Some(if w.agent {
        AuthorParam::Agent
    } else {
        AuthorParam::User
    })
}

fn parse_key(s: &str) -> Result<OverlayKeyParam> {
    let parts: Vec<&str> = s.split(':').collect();
    let [at, x, y, w] = parts.as_slice() else {
        anyhow::bail!("a key is `TIME:X:Y:WIDTH`, e.g. `1s:0.7:0.1:0.2` (got {s:?})");
    };
    let num = |v: &str, what: &str| -> Result<f64> {
        v.parse()
            .map_err(|_| anyhow::anyhow!("key {s:?}: {what} {v:?} is not a number"))
    };
    Ok(OverlayKeyParam {
        at: (*at).to_string(),
        x: num(x, "x")?,
        y: num(y, "y")?,
        width: num(w, "width")?,
    })
}

pub fn run(cmd: OverlayCmd, common: &Common) -> Result<()> {
    let api = live::Api::connect_writable(common)?;
    let (path, body) = match cmd {
        OverlayCmd::Add(a) => {
            let params = AddOverlayParams {
                preset: match a.preset {
                    PresetArg::Watermark => OverlayPresetParam::Watermark,
                    PresetArg::CornerCard => OverlayPresetParam::CornerCard,
                    PresetArg::SubscribeCard => OverlayPresetParam::SubscribeCard,
                    PresetArg::Custom => OverlayPresetParam::Custom,
                },
                image: a.image,
                track: a.track,
                start: a.start,
                end: a.end,
                duration: a.duration,
                corner: a.corner,
                width: a.width,
                opacity: a.opacity,
                x: a.x,
                y: a.y,
                slide: a.slide,
                author: author(&a.write),
                expected_revision: a.write.expected_revision,
            };
            ("/v1/add_overlay", serde_json::to_value(params)?)
        }
        OverlayCmd::Edit(e) => {
            let keys = if e.clear_keys {
                Some(Vec::new())
            } else if e.keys.is_empty() {
                None
            } else {
                Some(
                    e.keys
                        .iter()
                        .map(|k| parse_key(k))
                        .collect::<Result<Vec<_>>>()?,
                )
            };
            let params = EditOverlayParams {
                clip: e.clip,
                image: e.image,
                x: e.x,
                y: e.y,
                width: e.width,
                opacity: e.opacity,
                keys,
                author: author(&e.write),
                expected_revision: e.write.expected_revision,
            };
            ("/v1/edit_overlay", serde_json::to_value(params)?)
        }
    };
    let (revision, w): (u64, live::Written) = api.post_typed(path, &body, false)?;
    if common.json {
        return print_json(&serde_json::json!({
            "revision": revision,
            "summary": w.summary,
            "notes": w.notes,
        }));
    }
    report_written(revision, &w, false)
}
