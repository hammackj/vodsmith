//! `vodsmith youtube connect|status|quota|upload|disconnect`: uploading
//! rendered episodes with the YouTube Data API (see `vodsmith_api::youtube`).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use clap::Subcommand;
use serde_json::json;
use vodsmith_api::youtube::oauth::{self, Token};
use vodsmith_api::youtube::quota::{self, Ledger};
use vodsmith_api::youtube::upload::{self, Privacy, UploadOptions, Uploader};
use vodsmith_api::youtube::{Endpoints, Files, channel};
use vodsmith_core::time::unix_secs_i64 as now;

use super::{Common, print_json};

#[derive(Subcommand)]
pub enum YoutubeCmd {
    /// Sign in to the channel in the browser (once). Needs the OAuth client
    /// from Google Cloud ("Desktop app" credentials) in
    /// ~/.config/vodsmith/youtube-client.json, or give it with --client.
    Connect {
        /// The downloaded `client_secret_*.json`; copied into the config.
        #[arg(long)]
        client: Option<PathBuf>,
        /// Print the sign-in address instead of opening the browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Forget the sign-in (removes the stored token).
    Disconnect,
    /// The channel signed in to and today's quota; with -p, the project's
    /// upload too.
    Status,
    /// Today's quota. --limit and --insert-limit set the project's daily
    /// allowances of units and of video inserts when Google raised them;
    /// --used and --inserts correct today's counts.
    Quota {
        #[arg(long)]
        limit: Option<u32>,
        #[arg(long)]
        used: Option<u32>,
        #[arg(long)]
        insert_limit: Option<u32>,
        #[arg(long)]
        inserts: Option<u32>,
    },
    /// Upload the project's last render (-p) with its title, description,
    /// tags and thumbnail. A future release date becomes the publish time;
    /// otherwise it goes up private.
    Upload {
        /// private, unlisted or public (when there is no publish time).
        #[arg(long)]
        privacy: Option<String>,
        /// `YYYY-MM-DD HH:MM` local instead of the release date; "" for none.
        #[arg(long)]
        publish_at: Option<String>,
        #[arg(long)]
        no_thumbnail: bool,
        /// Upload even though the project was uploaded already.
        #[arg(long)]
        again: bool,
        /// Show what would go up and what it costs; send nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Link projects to their videos on the channel (uploaded in Studio,
    /// say), so they can be updated from VODsmith. Without -p it matches
    /// every project of the library by title, length and episode number
    /// and lists the matches; --apply saves them. With -p, --video links
    /// that project to a video (id or link) and --unlink forgets it.
    Link {
        /// The video for the project given with -p: id or YouTube link.
        #[arg(long)]
        video: Option<String>,
        /// Save the matches found (without -p); not the unsure ones (a short
        /// matched on its length alone) unless --all.
        #[arg(long)]
        apply: bool,
        /// With --apply, the unsure matches too.
        #[arg(long)]
        all: bool,
        /// Link even though the project is linked to another video.
        #[arg(long)]
        replace: bool,
        /// Forget the project's video (it stays on YouTube).
        #[arg(long)]
        unlink: bool,
    },
    /// The channel's playlists with their ids, for `vodsmith series edit
    /// --playlist`.
    Playlists,
    /// Put the project's (-p) video in its series' playlist (a short: the
    /// series' shorts playlist), unless it is there already. Without -p,
    /// every linked project whose series has a playlist and that VODsmith
    /// has not added yet. 1 unit to check, 50 to add.
    Playlist {
        /// List what would be added; send nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Read the linked videos again from YouTube (views, title, privacy):
    /// the project given with -p, else every linked project.
    Refresh,
    /// Send the project's (-p) title, description and tags, its release
    /// date as the publish time (a private video only), and with
    /// --thumbnail its thumbnail, to its video on YouTube. Only what
    /// differs is sent; --dry-run shows it.
    Update {
        /// Also set the thumbnail (50 units).
        #[arg(long)]
        thumbnail: bool,
        /// Only the thumbnail (and publish time), not the text.
        #[arg(long)]
        no_text: bool,
        /// Leave the publish time alone.
        #[arg(long)]
        no_schedule: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Get the project's (-p) video ready on YouTube from its Nox card: the
    /// card's title (an episode's name, a short's title) and due date go
    /// into the project, then its linked video gets the title, description,
    /// tags, thumbnail and publish time. Without a linked video, --upload
    /// uploads the render instead. --dry-run shows all of it and changes
    /// nothing. Only with the `nox` feature.
    #[cfg(feature = "nox")]
    Prep {
        #[arg(long)]
        dry_run: bool,
        /// Keep the video's thumbnail.
        #[arg(long)]
        no_thumbnail: bool,
        /// Upload the render when the project has no video yet (one video
        /// insert).
        #[arg(long)]
        upload: bool,
    },
}

fn files() -> Result<Files> {
    Files::default_files().ok_or_else(|| anyhow!("no config folder"))
}

pub fn run(cmd: YoutubeCmd, common: &Common) -> Result<()> {
    let files = files()?;
    match cmd {
        YoutubeCmd::Connect { client, no_browser } => connect(&files, client, no_browser),
        YoutubeCmd::Disconnect => {
            if files.token.is_file() {
                std::fs::remove_file(&files.token)
                    .with_context(|| format!("removing {}", files.token.display()))?;
                println!(
                    "Disconnected from YouTube (removed {}).",
                    files.token.display()
                );
            } else {
                println!("Not connected.");
            }
            Ok(())
        }
        YoutubeCmd::Status => status(&files, common),
        YoutubeCmd::Link {
            video,
            apply,
            all,
            replace,
            unlink,
        } => link(&files, common, video, apply, all, replace, unlink),
        YoutubeCmd::Refresh => refresh(&files, common),
        YoutubeCmd::Playlists => playlists(&files, common),
        YoutubeCmd::Playlist { dry_run } => playlist(&files, common, dry_run),
        YoutubeCmd::Update {
            thumbnail,
            no_text,
            no_schedule,
            dry_run,
        } => update(&files, common, !no_text, !no_schedule, thumbnail, dry_run),
        #[cfg(feature = "nox")]
        YoutubeCmd::Prep {
            dry_run,
            no_thumbnail,
            upload,
        } => prep(&files, common, dry_run, !no_thumbnail, upload),
        YoutubeCmd::Quota {
            limit,
            used,
            insert_limit,
            inserts,
        } => {
            let l = quota::update(&files.quota, |l| {
                if let Some(n) = limit {
                    l.limit = (n != quota::DAILY_LIMIT).then_some(n);
                }
                if let Some(n) = used {
                    l.used = n;
                    l.exhausted = false;
                }
                if let Some(n) = insert_limit {
                    l.insert_limit = (n != quota::INSERT_LIMIT).then_some(n);
                }
                if let Some(n) = inserts {
                    l.inserts = n;
                    l.inserts_exhausted = false;
                }
                l.clone()
            })?;
            let s = l.status(now());
            if common.json {
                return print_json(&s);
            }
            println!("{}", s.line());
            for c in &l.log {
                let unit = match c.pool {
                    quota::Pool::Units => "",
                    quota::Pool::Inserts => " insert",
                };
                println!("  {:>5}{unit}  {}", c.units, c.what);
            }
            Ok(())
        }
        YoutubeCmd::Upload {
            privacy,
            publish_at,
            no_thumbnail,
            again,
            dry_run,
        } => {
            let privacy = privacy
                .map(|p| {
                    Privacy::parse(&p)
                        .ok_or_else(|| anyhow!("--privacy {p:?}: private, unlisted or public"))
                })
                .transpose()?;
            let opts = UploadOptions {
                privacy,
                publish_at,
                no_thumbnail,
                again,
            };
            upload(&files, common, &opts, dry_run)
        }
    }
}

/// Checks the OAuth client file `src` and saves it as `files.client`:
/// readable by the user only from the first byte (0600, in a 0700 folder
/// made if missing), and atomically, so a bad file replaces nothing.
fn save_client(files: &Files, src: &std::path::Path) -> Result<()> {
    let bytes = std::fs::read(src).with_context(|| format!("reading {}", src.display()))?;
    oauth::load_client(src).map_err(|e| anyhow!("{e}"))?;
    vodsmith_api::private_fs::write_private_atomic(&files.client, &bytes)
        .with_context(|| format!("writing {}", files.client.display()))
}

fn connect(files: &Files, client: Option<PathBuf>, no_browser: bool) -> Result<()> {
    if let Some(src) = client {
        save_client(files, &src)?;
        println!("OAuth client saved to {}", files.client.display());
    }
    let client = oauth::load_client(&files.client).map_err(|e| anyhow!("{e}"))?;
    let ep = Endpoints::default();
    let login = oauth::begin(&ep, &client).map_err(|e| anyhow!("{e}"))?;
    println!(
        "Sign in to YouTube with the channel's Google account:\n\n  {}\n",
        login.url
    );
    if !no_browser && vodsmith_media::dirs::desktop_allowed() {
        let _ =
            crate::desktop::spawn_detached(std::process::Command::new("xdg-open").arg(&login.url));
    }
    println!("Waiting for the browser (5 minutes)...");
    let http = vodsmith_api::youtube::Http::new();
    let mut token: Token = login
        .finish(&http, Duration::from_secs(300))
        .map_err(|e| anyhow!("{e}"))?;
    // A new sign-in may be another channel: look it up again.
    token.channel_id = None;
    token.channel_title = None;
    oauth::save_token(&files.token, &token).map_err(|e| anyhow!("{e}"))?;
    match vodsmith_api::youtube::fill_channel(files, ep) {
        Ok(title) => println!("Connected to the channel {:?}.", title.unwrap_or_default()),
        Err(e) => println!(
            "Connected (the channel name could not be read: {e}). \
             `vodsmith youtube status` tries again."
        ),
    }
    println!("{}", Ledger::load(&files.quota).status(now()).line());
    Ok(())
}

fn status(files: &Files, common: &Common) -> Result<()> {
    // A sign-in whose channel lookup failed: try it again.
    let mut retry_error = None;
    if oauth::load_token(&files.token).is_some_and(|t| t.channel_title.is_none())
        && let Err(e) = vodsmith_api::youtube::fill_channel(files, Endpoints::default())
    {
        retry_error = Some(e.to_string());
    }
    let token = oauth::load_token(&files.token);
    let quota = Ledger::load(&files.quota).status(now());
    let project = match &common.project {
        Some(_) => {
            let dir = super::project::find_dir(common.project.as_deref())?;
            Some((upload::load_state(&dir), dir))
        }
        None => None,
    };
    if common.json {
        return print_json(&json!({
            "client": files.client.is_file(),
            "connected": token.is_some(),
            "channel": token.as_ref().and_then(|t| t.channel_title.clone()),
            "channel_error": retry_error,
            "quota": quota,
            "project": project.as_ref().map(|(s, _)| s),
        }));
    }
    match &token {
        Some(t) => println!(
            "Connected to {}",
            t.channel_title.as_deref().unwrap_or("YouTube")
        ),
        None if files.client.is_file() => {
            println!("Not connected: run `vodsmith youtube connect`")
        }
        None => println!(
            "Not connected: put the OAuth client in {} and run `vodsmith youtube connect`",
            files.client.display()
        ),
    }
    if let Some(e) = &retry_error {
        println!("The channel name could not be read: {e}");
    }
    println!("{}", quota.line());
    if let Some((s, dir)) = project {
        match (&s.video_id, &s.session) {
            (Some(id), _) => {
                let how = if s.linked_at.is_some() {
                    "linked to"
                } else {
                    "uploaded as"
                };
                let seen = s.remote.as_ref().map_or_else(String::new, |r| {
                    format!(" ({}, {} views)", r.privacy, r.views)
                });
                println!("{}: {how} https://youtu.be/{id}{seen}", dir.display());
                let changed = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&dir))
                    .ok()
                    .and_then(|p| channel::changes(&dir, &p).ok());
                if let Some(c) = changed {
                    if c.text.any() {
                        println!(
                            "  differs from YouTube: {} (`vodsmith youtube update -p DIR`)",
                            c.text.names().join(", ")
                        );
                    } else if c.remote.is_some() {
                        println!("  title, description and tags match YouTube");
                    }
                }
            }
            (None, Some(_)) => println!(
                "{}: upload under way, {:.0}% sent",
                dir.display(),
                s.sent as f64 * 100.0 / s.size.max(1) as f64
            ),
            (None, None) => println!("{}: not uploaded", dir.display()),
        }
    }
    Ok(())
}

fn upload(files: &Files, common: &Common, opts: &UploadOptions, dry_run: bool) -> Result<()> {
    let dir = super::project::find_dir(common.project.as_deref())?;
    let project = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&dir))
        .with_context(|| format!("loading {}", dir.display()))?;
    let plan = upload::plan(&dir, &project, opts).map_err(|e| anyhow!("{e}"))?;
    let quota = Ledger::load(&files.quota).status(now());
    if dry_run {
        if common.json {
            return print_json(&json!({"plan": plan, "quota": quota}));
        }
        println!(
            "Would upload {} ({:.1} GB)",
            plan.video.display(),
            plan.size as f64 / 1e9
        );
        println!("  title:     {}", plan.title);
        println!(
            "  privacy:   {}",
            match &plan.publish_local {
                Some(t) => format!("private, publishes {t}"),
                None => plan.privacy.as_str().to_string(),
            }
        );
        println!("  tags:      {}", plan.tags.join(", "));
        println!(
            "  thumbnail: {}",
            plan.thumbnail
                .as_ref()
                .map_or("none".to_string(), |p| p.display().to_string())
        );
        if let Some(l) = &plan.playlist {
            println!("  playlist:  {l}");
        }
        println!(
            "  costs 1 video insert and {} units; {}",
            plan.cost,
            quota.line()
        );
        if let Some(id) = &plan.uploaded_as {
            println!("  already uploaded as https://youtu.be/{id} (needs --again)");
        }
        for w in &plan.warnings {
            println!("  warning: {w}");
        }
        return Ok(());
    }
    let uploader = Uploader::new(files, Endpoints::default()).map_err(|e| anyhow!("{e}"))?;
    let cancel = AtomicBool::new(false);
    let mut last = -1i64;
    let started = std::time::Instant::now();
    let done = uploader
        .upload(&dir, &plan, opts, &cancel, &mut |sent, total| {
            let pct = (sent * 100 / total.max(1)) as i64;
            if pct != last {
                last = pct;
                let mbps = sent as f64 * 8.0 / 1e6 / started.elapsed().as_secs_f64().max(0.001);
                eprint!(
                    "\r  {pct:>3}%  {:.1} of {:.1} GB  {mbps:.0} Mbit/s   ",
                    sent as f64 / 1e9,
                    total as f64 / 1e9
                );
            }
        })
        .map_err(|e| anyhow!("{e}"))?;
    eprintln!();
    after_upload(&dir, &done);
    if common.json {
        return print_json(
            &json!({"uploaded": done, "quota": Ledger::load(&files.quota).status(now())}),
        );
    }
    println!("Uploaded: {}", done.url);
    for w in &done.warnings {
        println!("  warning: {w}");
    }
    println!("{}", Ledger::load(&files.quota).status(now()).line());
    // A video without a publish time stays as it is: say so.
    if !matches!(done.privacy, Privacy::Public) && done.publish_local.is_none() {
        println!(
            "  It is {}: publish it in YouTube Studio when it is ready.",
            done.privacy.as_str()
        );
    }
    Ok(())
}

/// After an upload: the comment on the video's Nox card, when it has one,
/// the card waits for scheduling, and the card is brought up to date
/// (nothing without the `nox` feature).
pub(super) fn after_upload(dir: &std::path::Path, done: &upload::Uploaded) {
    if let Err(e) = vodsmith_api::hooks::uploaded(dir, &done.comment()) {
        eprintln!("warning: updating the Nox card failed: {e}");
    }
    nox_refresh(dir);
}

fn uploader(files: &Files) -> Result<Uploader> {
    Uploader::new(files, Endpoints::default()).map_err(|e| anyhow!("{e}"))
}

/// Comments on the project's Nox card, when it has one.
fn nox_comment(dir: &std::path::Path, text: &str) {
    if let Err(e) = vodsmith_api::hooks::comment(dir, text) {
        eprintln!("warning: the Nox comment failed: {e}");
    }
}

#[allow(clippy::too_many_arguments)]
fn link(
    files: &Files,
    common: &Common,
    video: Option<String>,
    apply: bool,
    all: bool,
    replace: bool,
    unlink: bool,
) -> Result<()> {
    if let Some(p) = &common.project {
        let dir = super::project::find_dir(Some(p.as_path()))?;
        if unlink {
            channel::unlink(&dir).map_err(|e| anyhow!("{e}"))?;
            println!("{}: no longer linked", dir.display());
            return Ok(());
        }
        let raw =
            video.ok_or_else(|| anyhow!("give --video ID or a YouTube link (or --unlink)"))?;
        let id = channel::video_id_of(&raw)
            .ok_or_else(|| anyhow!("{raw:?} is not a YouTube video id or link"))?;
        let v = uploader(files)?
            .videos(std::slice::from_ref(&id))
            .map_err(|e| anyhow!("{e}"))?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("https://youtu.be/{id} is not a video this channel can see"))?;
        channel::link(&dir, &v, replace).map_err(|e| anyhow!("{e}"))?;
        nox_comment(&dir, &format!("**Linked** {} ({})", v.url(), v.privacy));
        nox_refresh(&dir);
        if common.json {
            return print_json(&json!({"linked": dir, "video": v}));
        }
        println!(
            "{} -> {} {:?} ({})",
            dir.display(),
            v.url(),
            v.title,
            v.privacy
        );
        return Ok(());
    }
    if video.is_some() || unlink {
        return Err(anyhow!("--video and --unlink need the project (-p)"));
    }
    let videos = uploader(files)?.uploads().map_err(|e| anyhow!("{e}"))?;
    let cands = channel::candidates(None);
    let proposals = channel::propose(&cands, &videos);
    let linked = cands.iter().filter(|c| c.video_id.is_some()).count();
    let chosen: Vec<&channel::Proposal> = proposals.iter().filter(|p| all || !p.unsure).collect();
    if apply {
        for p in &chosen {
            channel::link(&p.dir, &p.video, false).map_err(|e| anyhow!("{e}"))?;
            nox_comment(
                &p.dir,
                &format!("**Linked** {} ({})", p.video.url(), p.video.privacy),
            );
        }
    }
    if common.json {
        return print_json(&json!({
            "videos": videos.len(),
            "already_linked": linked,
            "proposals": proposals,
            "applied": apply,
        }));
    }
    println!(
        "{} videos on the channel; {linked} projects linked already.",
        videos.len()
    );
    if proposals.is_empty() {
        println!("No new matches.");
    }
    for p in &proposals {
        println!(
            "  {}{}\n    {:?}\n    -> {} {:?} ({}; {})",
            if p.unsure { "UNSURE " } else { "" },
            p.dir.display(),
            p.project_title,
            p.video.url(),
            p.video.title,
            p.video.privacy,
            p.reason
        );
    }
    if !proposals.is_empty() {
        let unsure = proposals.iter().filter(|p| p.unsure).count();
        if apply {
            println!("Linked {}.", chosen.len());
        } else if unsure > 0 {
            println!(
                "Run again with --apply to link the sure ones ({unsure} UNSURE left out; \
                 --all takes them too, or link those one by one with -p DIR --video URL)."
            );
        } else {
            println!("Run again with --apply to link these.");
        }
    }
    println!("{}", Ledger::load(&files.quota).status(now()).line());
    Ok(())
}

fn refresh(files: &Files, common: &Common) -> Result<()> {
    let dirs: Vec<std::path::PathBuf> = match &common.project {
        Some(p) => vec![super::project::find_dir(Some(p.as_path()))?],
        None => channel::candidates(None)
            .into_iter()
            .filter(|c| c.video_id.is_some())
            .map(|c| c.dir)
            .collect(),
    };
    let r = uploader(files)?
        .refresh(&dirs)
        .map_err(|e| anyhow!("{e}"))?;
    if common.json {
        return print_json(&r);
    }
    println!("Read {} linked videos.", r.read);
    for (dir, id) in &r.missing {
        println!(
            "  {}: https://youtu.be/{id} is gone from the channel (`link -p DIR --unlink` forgets it)",
            dir.display()
        );
    }
    Ok(())
}

fn playlists(files: &Files, common: &Common) -> Result<()> {
    let lists = uploader(files)?.playlists().map_err(|e| anyhow!("{e}"))?;
    if common.json {
        return print_json(&lists);
    }
    if lists.is_empty() {
        println!("The channel has no playlists.");
    }
    for l in &lists {
        println!("{:<36} {:>4} videos  {}", l.id, l.videos, l.title);
    }
    Ok(())
}

fn playlist(files: &Files, common: &Common, dry_run: bool) -> Result<()> {
    let load = |dir: &std::path::Path| {
        vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(dir))
            .with_context(|| format!("loading {}", dir.display()))
    };
    let mut todo = Vec::new();
    match &common.project {
        Some(p) => {
            let dir = super::project::find_dir(Some(p.as_path()))?;
            let project = load(&dir)?;
            if upload::load_state(&dir).video_id.is_none() {
                return Err(anyhow!("{}: not on YouTube yet", dir.display()));
            }
            todo.push((dir, project));
        }
        None => {
            for c in channel::candidates(None) {
                if c.video_id.is_none() {
                    continue;
                }
                let Ok(project) = load(&c.dir) else { continue };
                let Some(list) = vodsmith_media::library::playlist_for(&c.dir, &project.metadata)
                else {
                    continue;
                };
                if !upload::load_state(&c.dir).playlists.contains(&list) {
                    todo.push((c.dir, project));
                }
            }
        }
    }
    if dry_run {
        let rows: Vec<_> = todo
            .iter()
            .map(|(dir, p)| {
                json!({
                    "dir": dir,
                    "video_id": upload::load_state(dir).video_id,
                    "playlist": vodsmith_media::library::playlist_for(dir, &p.metadata),
                })
            })
            .collect();
        if common.json {
            return print_json(&rows);
        }
        if rows.is_empty() {
            println!("Nothing to add.");
        }
        for r in &rows {
            println!(
                "{}: {} -> {}",
                r["dir"].as_str().unwrap_or_default(),
                r["video_id"].as_str().unwrap_or_default(),
                r["playlist"]
                    .as_str()
                    .unwrap_or("(the series has no playlist)")
            );
        }
        return Ok(());
    }
    let u = uploader(files)?;
    let mut out = Vec::new();
    for (dir, project) in &todo {
        let r = u.ensure_playlist(dir, project).map_err(|e| anyhow!("{e}"));
        if !common.json {
            match &r {
                Ok(channel::PlaylistAdd::Added(l)) => println!("{}: added to {l}", dir.display()),
                Ok(channel::PlaylistAdd::Already(l)) => {
                    println!("{}: already in {l}", dir.display())
                }
                Ok(channel::PlaylistAdd::NoPlaylist) => println!(
                    "{}: its series has no playlist (`vodsmith series edit ID --playlist`)",
                    dir.display()
                ),
                Err(e) => println!("{}: {e}", dir.display()),
            }
        }
        out.push(json!({"dir": dir, "result": r.map_err(|e| e.to_string())}));
    }
    if common.json {
        return print_json(&out);
    }
    if todo.is_empty() {
        println!("Nothing to add.");
    }
    println!("{}", Ledger::load(&files.quota).status(now()).line());
    Ok(())
}

/// The first line where `a` and `b` differ, for a short description diff.
fn first_difference(a: &str, b: &str) -> String {
    let (la, lb): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    for i in 0..la.len().max(lb.len()) {
        let (x, y) = (la.get(i).copied(), lb.get(i).copied());
        if x.map(str::trim_end) != y.map(str::trim_end) {
            return format!(
                "line {}: {:?} -> {:?}",
                i + 1,
                y.unwrap_or("(nothing)"),
                x.unwrap_or("(nothing)")
            );
        }
    }
    String::new()
}

/// Prints what an update would send (`c`, from a fresh read).
fn print_changes(c: &channel::Changes, text: bool, schedule: bool, thumbnail: bool) -> Result<()> {
    let Some(r) = &c.remote else {
        return Err(anyhow!("{} is not on the channel any more", c.url));
    };
    let live = match (&r.privacy[..], &r.publish_at) {
        ("private", Some(at)) => format!("private, publishes {at}"),
        (p, _) => p.to_string(),
    };
    println!("{} ({live}, {} views)", c.url, r.views);
    if text {
        if c.text.title {
            println!("  title:       {:?} -> {:?}", r.title, c.local.title);
        }
        if c.text.description {
            println!(
                "  description: {}",
                first_difference(&c.local.description, &r.description)
            );
        }
        if c.text.tags {
            println!(
                "  tags:        {} -> {}",
                r.tags.join(", "),
                c.local.tags.join(", ")
            );
        }
        if !c.text.any() {
            println!("  title, description and tags match");
        }
    }
    if schedule {
        match &c.schedule {
            Some(s) => println!("  publish:     private until {}", s.local),
            None => println!("  publish:     nothing to change"),
        }
    }
    if thumbnail {
        println!(
            "  thumbnail:   {}",
            match (&c.thumbnail, c.thumbnail_changed) {
                (None, _) => "none to send".to_string(),
                (Some(p), Some(false)) => format!("{} (already set)", p.display()),
                (Some(p), _) => format!("would set {}", p.display()),
            }
        );
    }
    for w in &c.warnings {
        println!("  warning: {w}");
    }
    Ok(())
}

/// Units an update of `c` takes.
fn update_cost(c: &channel::Changes, text: bool, schedule: bool, thumbnail: bool) -> u32 {
    let body = (text && c.text.any()) || (schedule && c.schedule.is_some());
    let thumb = thumbnail && c.thumbnail.is_some() && c.thumbnail_changed != Some(false);
    if body {
        c.cost(thumb)
    } else if thumb {
        50
    } else {
        0
    }
}

fn update(
    files: &Files,
    common: &Common,
    text: bool,
    schedule: bool,
    thumbnail: bool,
    dry_run: bool,
) -> Result<()> {
    let dir = super::project::find_dir(common.project.as_deref())?;
    let project = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&dir))
        .map_err(|e| anyhow!("{e:#}"))?;
    if dry_run {
        // Read the video first so the comparison is with what is live.
        let up = uploader(files)?;
        up.refresh(std::slice::from_ref(&dir))
            .map_err(|e| anyhow!("{e}"))?;
        let c = channel::changes(&dir, &project).map_err(|e| anyhow!("{e}"))?;
        if common.json {
            return print_json(&c);
        }
        print_changes(&c, text, schedule, thumbnail)?;
        println!(
            "  costs about {} units; {}",
            update_cost(&c, text, schedule, thumbnail),
            Ledger::load(&files.quota).status(now()).line()
        );
        return Ok(());
    }
    let done = uploader(files)?
        .push(&dir, &project, text, schedule, thumbnail)
        .map_err(|e| anyhow!("{e}"))?;
    if !done.sent.is_empty() || done.thumbnail_set {
        nox_comment(&dir, &format!("**Updated on YouTube** {}", done.summary()));
        nox_refresh(&dir);
    }
    if common.json {
        return print_json(&done);
    }
    println!("{}", done.summary());
    for w in &done.warnings {
        println!("  warning: {w}");
    }
    println!("{}", Ledger::load(&files.quota).status(now()).line());
    Ok(())
}

/// Brings the project's Nox card up to date (its YouTube line, say), when
/// Nox is set up; a failure is only a warning.
fn nox_refresh(dir: &std::path::Path) {
    if let Err(e) = vodsmith_api::hooks::sync_now(dir) {
        eprintln!("warning: the Nox card was not updated: {e}");
    }
}

/// `vodsmith youtube prep`: the card's title and date into the project, then
/// the project onto its video (or uploaded, with `upload`).
#[cfg(feature = "nox")]
fn prep(
    files: &Files,
    common: &Common,
    dry_run: bool,
    thumbnail: bool,
    upload_it: bool,
) -> Result<()> {
    use vodsmith_api::nox::worker::from_card;
    let dir = super::project::find_dir(common.project.as_deref())?;
    let paths = vodsmith_core::io::ProjectPaths::new(&dir);
    let project = vodsmith_core::io::load(&paths).map_err(|e| anyhow!("{e:#}"))?;
    let client = super::nox::connect()?;

    // 1. The card.
    let mut state = vodsmith_api::nox::sync::load_state(&dir);
    if state.card_id.is_empty() {
        if dry_run {
            return Err(anyhow!(
                "the project has no Nox card linked yet: run `vodsmith nox sync -p {}` first",
                dir.display()
            ));
        }
        let r = vodsmith_api::nox::sync::sync_dir(&client, &dir).map_err(|e| anyhow!("{e}"))?;
        state = vodsmith_api::nox::sync::load_state(&dir);
        if state.card_id.is_empty() {
            return Err(anyhow!(
                "no Nox card for the project: {}",
                r.done.join(", ")
            ));
        }
    }
    let card = client.card(&state.card_id).map_err(|e| anyhow!("{e}"))?;
    println!(
        "Card {} \"{}\" ({})",
        state.reference, card.title, card.column
    );
    let pulls = from_card(client.names(), &dir, &card, &project);
    for f in &pulls {
        println!(
            "  {}: {:?} -> {:?}{}",
            f.what,
            f.project,
            f.card,
            if dry_run { "" } else { " (set)" }
        );
    }
    if pulls.is_empty() {
        println!("  the project already has the card's title and date");
    }
    let project = if dry_run || pulls.is_empty() {
        // The edits applied in memory, for what would go to YouTube.
        let mut p = project;
        for f in &pulls {
            f.edit.clone().apply(&mut p).map_err(|e| anyhow!("{e}"))?;
        }
        p
    } else {
        let one = Common {
            project: Some(dir.clone()),
            json: false,
        };
        let api = super::live::Api::connect_writable(&one)?;
        for f in &pulls {
            api.edit(f.edit.clone(), vodsmith_core::model::Author::Agent, None)?;
        }
        drop(api);
        // Saved (by the editor when it has the project open): read it back.
        let mut p = vodsmith_core::io::load(&paths).map_err(|e| anyhow!("{e:#}"))?;
        for _ in 0..20 {
            if from_card(client.names(), &dir, &card, &p).is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            p = vodsmith_core::io::load(&paths).map_err(|e| anyhow!("{e:#}"))?;
        }
        p
    };

    // 2. YouTube.
    let yt = upload::load_state(&dir);
    if yt.video_id.is_none() {
        if !upload_it {
            let plan = upload::plan(&dir, &project, &UploadOptions::default())
                .map_err(|e| anyhow!("{e}"))?;
            println!(
                "No video on YouTube yet. With --upload: {} ({:.1} GB), \"{}\", {}, 1 video insert and {} units.",
                plan.video.display(),
                plan.size as f64 / 1e9,
                plan.title,
                plan.publish_local
                    .as_deref()
                    .map_or(plan.privacy.as_str().to_string(), |t| format!(
                        "private until {t}"
                    )),
                plan.cost
            );
            println!(
                "  (or link one: vodsmith youtube link -p {} --video ID)",
                dir.display()
            );
            return Ok(());
        }
        let one = Common {
            project: Some(dir.clone()),
            json: common.json,
        };
        upload(files, &one, &UploadOptions::default(), dry_run)?;
        if !dry_run {
            nox_refresh(&dir);
        }
        return Ok(());
    }
    let up = uploader(files)?;
    up.refresh(std::slice::from_ref(&dir))
        .map_err(|e| anyhow!("{e}"))?;
    if dry_run {
        let c = channel::changes(&dir, &project).map_err(|e| anyhow!("{e}"))?;
        print_changes(&c, true, true, thumbnail)?;
        println!(
            "  costs about {} units; {}",
            update_cost(&c, true, true, thumbnail),
            Ledger::load(&files.quota).status(now()).line()
        );
        return Ok(());
    }
    let done = up
        .push(&dir, &project, true, true, thumbnail)
        .map_err(|e| anyhow!("{e}"))?;
    if !done.sent.is_empty() || done.thumbnail_set || !pulls.is_empty() {
        let mut text = format!("**Prepared on YouTube** {}", done.summary());
        if !pulls.is_empty() {
            text.push_str(&format!(
                " (from the card: {})",
                pulls.iter().map(|f| f.what).collect::<Vec<_>>().join(", ")
            ));
        }
        nox_comment(&dir, &text);
    }
    nox_refresh(&dir);
    if common.json {
        return print_json(&done);
    }
    println!("{}", done.summary());
    for w in &done.warnings {
        println!("  warning: {w}");
    }
    println!("{}", Ledger::load(&files.quota).status(now()).line());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const CLIENT: &str = r#"{"installed":{"client_id":"id.apps.example.com","client_secret":"s"}}"#;

    #[test]
    fn connect_client_works_on_a_fresh_config_folder_and_is_0600() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("client_secret.json");
        std::fs::write(&src, CLIENT).unwrap();
        let files = Files::in_dir(&t.path().join("fresh").join("vodsmith"));
        save_client(&files, &src).unwrap();
        assert_eq!(std::fs::read_to_string(&files.client).unwrap(), CLIENT);
        let mode = std::fs::metadata(&files.client)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(oauth::load_client(&files.client).is_ok());
        // Nothing but the client is left in the folder.
        let dir = files.client.parent().unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn a_bad_client_file_replaces_nothing() {
        let t = tempfile::tempdir().unwrap();
        let good = t.path().join("good.json");
        std::fs::write(&good, CLIENT).unwrap();
        let bad = t.path().join("bad.json");
        std::fs::write(&bad, "not json").unwrap();
        let files = Files::in_dir(&t.path().join("cfg"));
        save_client(&files, &good).unwrap();
        assert!(save_client(&files, &bad).is_err());
        assert_eq!(std::fs::read_to_string(&files.client).unwrap(), CLIENT);
    }
}
