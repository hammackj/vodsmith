//! `vodsmith frame` and `vodsmith thumbnail make|export`.
//!
//! `frame` saves the video frame at a timeline time as a JPG from the
//! original recording. It only reads the project, so it runs while the editor
//! has the project open; `--marker` also adds a Thumbnail marker (one undo
//! step), through the running editor's API when there is one.
//!
//! `thumbnail make` builds the episode's thumbnail from the series' Krita
//! template with headless Krita: the frame becomes a new layer under the
//! logos, the episode number is set, the `.kra` is saved in
//! `<project>/thumbnails/` and a JPG of at most 2 MB is exported next to it.
//! `thumbnail export` only re-exports the JPG after the `.kra` was changed
//! in Krita.

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Args, Subcommand};
use vodsmith_api::{
    AuthorParam, FrameParams, FrameResult, LayoutInfo, MakeResult, MakeThumbnailParams,
    RenderResult, RenderThumbnailParams, ThumbRoute,
};
use vodsmith_media::thumbmake;

use super::{Common, WriteOpts, bad_request, live, print_json, project};

#[derive(Args)]
pub struct FrameArgs {
    /// Timeline times to grab (`1:02:03.5`, `90s`, `5400f`).
    #[arg(required = true, value_name = "AT")]
    pub at: Vec<String>,
    /// A `.jpg` file to write (one time only) or a folder. Default
    /// `<project>/thumbnails/frames`.
    #[arg(short, long, value_name = "PATH")]
    pub out: Option<PathBuf>,
    /// Also add a Thumbnail marker at each time (one undo step).
    #[arg(long)]
    pub marker: bool,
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

fn absolute(p: &Path) -> String {
    std::path::absolute(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .display()
        .to_string()
}

fn kb(bytes: u64) -> String {
    format!("{} KB", bytes.div_ceil(1000))
}

pub fn frame(args: FrameArgs, common: &Common) -> Result<()> {
    if !args.marker && (args.write.agent || args.write.expected_revision.is_some()) {
        return Err(bad_request(
            "--agent and --expected-revision only apply with --marker",
        ));
    }
    let api = if args.marker {
        live::Api::connect_writable(common)?
    } else {
        live::Api::connect(common)?
    };
    let params = FrameParams {
        at: args.at,
        // The editor may run in another folder: send an absolute path.
        out: args.out.as_deref().map(absolute),
        marker: args.marker,
        author: author(&args.write),
        expected_revision: args.write.expected_revision,
    };
    let (_, out): (u64, FrameResult) = api.post_typed("/v1/frame", &params, true)?;
    if common.json {
        return print_json(&out);
    }
    for f in &out.frames {
        println!(
            "{}  (timeline {}, {}x{}, {})",
            f.path.display(),
            f.info.timeline,
            f.info.width,
            f.info.height,
            kb(f.bytes)
        );
    }
    if let Some(m) = &out.marker {
        println!("{}", m.summary);
    }
    Ok(())
}

#[derive(Subcommand)]
pub enum ThumbnailCmd {
    /// Make the episode's thumbnail from the series' Krita template (headless
    /// Krita, a few seconds): add the frame as a layer under the logos, set
    /// the episode number, save `<project>/thumbnails/<series>_ep<NN>.kra` and
    /// export the JPG (at most 2 MB) next to it.
    Make(MakeArgs),
    /// Export the JPG again from the episode's `.kra` (after changing it in
    /// Krita). Does not use Krita.
    Export(ExportArgs),
    /// Show the series' thumbnail layout: its slots, the preset it started
    /// from and the files each slot uses (read only).
    Layout,
}

/// `vodsmith thumbnail [--template] [--frame IMAGE] [--title TEXT]` or one of
/// the subcommands.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ThumbnailArgs {
    #[command(subcommand)]
    pub cmd: Option<ThumbnailCmd>,
    #[command(flatten)]
    pub render: RenderArgs,
}

#[derive(Args)]
pub struct RenderArgs {
    /// Draw the thumbnail from the series' layout (an error when the series
    /// has none). Without it, and without --krita, the layout is used when
    /// the series has one and no Krita template, else the Krita template
    /// (as the editor offers).
    #[arg(long, conflicts_with = "krita")]
    pub template: bool,
    /// Use the Krita template even when the series has a layout.
    #[arg(long)]
    pub krita: bool,
    /// The background image (a grabbed frame or a game screenshot). Default:
    /// the frame the episode's thumbnail was last made from.
    #[arg(long, value_name = "IMAGE")]
    pub frame: Option<PathBuf>,
    /// Replaces the episode title on the thumbnail only (layout).
    #[arg(long, value_name = "TEXT")]
    pub title: Option<String>,
    /// Krita: start from this `.kra`.
    #[arg(long, value_name = "KRA", requires = "krita")]
    pub kra: Option<PathBuf>,
    /// Krita: replace the episode's `.kra` when it exists.
    #[arg(long, requires = "krita")]
    pub replace: bool,
    /// Krita: save an assumed episode number to the project.
    #[arg(long, requires = "krita")]
    pub save_episode: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Args)]
pub struct MakeArgs {
    /// Take the background from this timeline time (grabs the frame first).
    #[arg(long, value_name = "AT", conflicts_with = "image")]
    pub from_frame: Option<String>,
    /// Use this image file as the background (a grabbed frame, or a game
    /// screenshot such as EQ000053.jpg).
    #[arg(long, value_name = "FILE")]
    pub image: Option<PathBuf>,
    /// Start from this `.kra` instead of the previous episode's or the
    /// series' template.
    #[arg(long, value_name = "KRA")]
    pub template: Option<PathBuf>,
    /// Replace the episode's `.kra` when it already exists.
    #[arg(long)]
    pub replace: bool,
    /// When the project has no episode number, the template's number plus one
    /// is used; this saves it to the project (one undo step).
    #[arg(long)]
    pub save_episode: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Args)]
pub struct ExportArgs {
    /// The `.kra` to export (default `<project>/thumbnails/<series>_ep<NN>.kra`).
    /// The JPG is written next to it.
    #[arg(long, value_name = "KRA")]
    pub kra: Option<PathBuf>,
}

pub fn run(args: ThumbnailArgs, common: &Common) -> Result<()> {
    match args.cmd {
        Some(ThumbnailCmd::Make(a)) => make(a, common),
        Some(ThumbnailCmd::Export(a)) => export(a, common),
        Some(ThumbnailCmd::Layout) => layout(common),
        None => render(args.render, common),
    }
}

fn render(args: RenderArgs, common: &Common) -> Result<()> {
    if !args.template && !args.krita && args.frame.is_none() && args.title.is_none() {
        return Err(bad_request(
            "give --template (with --frame IMAGE and --title TEXT), or a subcommand: make, export, layout",
        ));
    }
    if !args.save_episode && (args.write.agent || args.write.expected_revision.is_some()) {
        return Err(bad_request(
            "--agent and --expected-revision only apply with --save-episode",
        ));
    }
    let api = if args.save_episode {
        live::Api::connect_writable(common)?
    } else {
        live::Api::connect(common)?
    };
    let params = RenderThumbnailParams {
        frame: args.frame.as_deref().map(absolute),
        title: args.title,
        route: if args.template {
            ThumbRoute::Layout
        } else if args.krita {
            ThumbRoute::Krita
        } else {
            ThumbRoute::Auto
        },
        template: args.kra.as_deref().map(absolute),
        replace: args.replace,
        save_episode: args.save_episode,
        author: author(&args.write),
        expected_revision: args.write.expected_revision,
    };
    let (_, out): (u64, RenderResult) = api.post_typed("/v1/thumbnail/render", &params, true)?;
    if common.json {
        return print_json(&out);
    }
    println!("{}", out.jpg.path.display());
    println!(
        "  {}x{}, {}, JPG quality {}",
        out.jpg.width,
        out.jpg.height,
        kb(out.jpg.bytes),
        out.jpg.quality
    );
    if let Some(png) = &out.jpg.png {
        println!("{}  (PNG, under 2 MB: upload this one)", png.display());
    }
    match out.route {
        ThumbRoute::Krita => {
            if let Some(k) = &out.krita {
                println!("krita file  {}", k.made.kra.display());
                for n in &k.made.notes {
                    println!("note: {n}");
                }
            }
        }
        _ => {
            if let Some(f) = &out.frame {
                println!("frame       {}", f.display());
            }
            if let Some(t) = &out.title {
                println!("title       {t}");
            }
            for w in &out.warnings {
                eprintln!("warning: {w}");
            }
        }
    }
    Ok(())
}

fn layout(common: &Common) -> Result<()> {
    let api = live::Api::connect(common)?;
    let (_, out): (u64, LayoutInfo) = api.get("/v1/thumbnail/layout", &())?;
    if common.json {
        return print_json(&out);
    }
    println!("{}", out.summary);
    if let Some(p) = &out.preset {
        println!("preset      {p}");
    }
    for s in &out.slots {
        let shown = if s.visible { "" } else { " (hidden)" };
        println!("  {:<14} {:<6} z {}{shown}", s.id, s.kind, s.z);
        if let Some(t) = &s.text {
            println!(
                "      text {t:?} from {:?}",
                s.pattern.as_deref().unwrap_or("")
            );
        }
        for a in &s.assets {
            println!(
                "      {} {}{}",
                a.kind,
                a.path.as_deref().unwrap_or("(not set)"),
                if a.present || a.path.is_none() {
                    ""
                } else {
                    "  MISSING"
                }
            );
        }
    }
    Ok(())
}

fn make(args: MakeArgs, common: &Common) -> Result<()> {
    if args.from_frame.is_none() && args.image.is_none() {
        return Err(bad_request("give --from-frame AT or --image FILE"));
    }
    if !args.save_episode && (args.write.agent || args.write.expected_revision.is_some()) {
        return Err(bad_request(
            "--agent and --expected-revision only apply with --save-episode",
        ));
    }
    let api = if args.save_episode {
        live::Api::connect_writable(common)?
    } else {
        live::Api::connect(common)?
    };
    let params = MakeThumbnailParams {
        from_frame: args.from_frame,
        image: args.image.as_deref().map(absolute),
        template: args.template.as_deref().map(absolute),
        replace: args.replace,
        save_episode: args.save_episode,
        author: author(&args.write),
        expected_revision: args.write.expected_revision,
    };
    let (_, out): (u64, MakeResult) = api.post_typed("/v1/thumbnail/make", &params, true)?;
    if common.json {
        return print_json(&out);
    }
    let m = &out.made;
    println!("{}", m.jpg.path.display());
    println!(
        "  {}x{}, {}, JPG quality {}",
        m.jpg.width,
        m.jpg.height,
        kb(m.jpg.bytes),
        m.jpg.quality
    );
    if let Some(png) = &m.jpg.png {
        println!("{}  (PNG, under 2 MB: upload this one)", png.display());
    }
    println!(
        "krita file  {}  (from {}: {})",
        m.kra.display(),
        m.template.source.label(),
        m.template.path.display()
    );
    println!("layer       {:?} above {:?}", m.layer, m.above);
    match &m.number {
        Some(n) => println!("episode     {} -> {} ({:?})", n.old, n.new, n.layer),
        None => println!("episode     {}", m.episode),
    }
    if m.episode_assumed {
        println!(
            "note: the project has no episode number; used the template's plus one ({}). {}",
            m.episode,
            if out.episode_saved {
                "Saved to the project."
            } else {
                "Run again with --save-episode (or `vodsmith episode --number N`) to keep it."
            }
        );
    }
    for n in &m.notes {
        println!("note: {n}");
    }
    println!("open in Krita to adjust: krita {}", m.kra.display());
    println!("then: vodsmith thumbnail export");
    Ok(())
}

fn export(args: ExportArgs, common: &Common) -> Result<()> {
    let out = match &args.kra {
        Some(kra) => {
            let kra = std::path::absolute(kra)?;
            vodsmith_media::kra::export_jpg(&kra, &kra.with_extension("jpg"))
        }
        None => {
            let session = project::open_read(common.project.as_deref())?;
            let meta = &session.project().metadata;
            let name = meta.series.clone().unwrap_or_else(|| {
                session
                    .paths()
                    .root()
                    .file_name()
                    .map_or_else(|| "project".into(), |n| n.to_string_lossy().into_owned())
            });
            let episode = meta.episode.ok_or_else(|| {
                bad_request("the project has no episode number; set it (`vodsmith episode --number N`) or give --kra")
            })?;
            thumbmake::export_again(session.paths(), &name, episode, None)
        }
    }
    .map_err(|e| match e {
        vodsmith_media::MediaError::Invalid(m) => bad_request(m),
        e => e.into(),
    })?;
    if common.json {
        return print_json(&out);
    }
    println!("{}", out.path.display());
    println!(
        "  {}x{}, {}, JPG quality {}",
        out.width,
        out.height,
        kb(out.bytes),
        out.quality
    );
    Ok(())
}
