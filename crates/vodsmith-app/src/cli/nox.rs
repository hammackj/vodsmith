//! `vodsmith nox status|sync|link|trust` (the `nox` feature): the
//! videos' cards on a Nox board. `status` only reads: for each video of
//! the library, its linked card, or the card it would link or create.
//! `sync` brings the cards up to date (`-p` one project, else every video
//! of the library). `trust` pins the server's CA certificate.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use clap::Subcommand;
use vodsmith_api::nox::rules::Match;
use vodsmith_api::nox::sync::{self, Event};
use vodsmith_media::series::SeriesList;

use super::{Common, print_json};

#[derive(Subcommand)]
pub enum NoxCmd {
    /// For each video: its card, or what linking would do. Reads only.
    Status,
    /// Link and update the cards: one project (`-p`), else every video.
    Sync,
    /// Link the project (-p) to a card by hand (`YT-1246`), then update it.
    Link {
        /// The card's reference or id.
        #[arg(long)]
        card: String,
    },
    /// Pin the server's CA certificate (a server with a private CA). Shows
    /// its SHA-256 fingerprint; it is pinned only when --fingerprint gives
    /// the same one (compare it with the server's, e.g. `openssl x509
    /// -noout -fingerprint -sha256 -in root.crt` on the server).
    Trust {
        /// The CA certificate file (PEM). Without it, the server is asked
        /// for it, without the token.
        #[arg(long)]
        file: Option<PathBuf>,
        /// The fingerprint you checked; without it nothing is pinned.
        #[arg(long)]
        fingerprint: Option<String>,
        /// Replace a CA that is pinned already.
        #[arg(long)]
        replace: bool,
    },
}

/// Every video of the library: (folder, series name).
fn videos(list: &SeriesList) -> Vec<(PathBuf, Option<String>)> {
    let mut out = Vec::new();
    for s in &list.series {
        let mut eps = list.episode_numbers(&s.id);
        eps.sort_by_key(|(_, n)| *n);
        out.extend(eps.into_iter().map(|(d, _)| (d, Some(s.name.clone()))));
    }
    if let Some(root) = list.root()
        && let Ok(v) = vodsmith_media::videos::VideoList::load_from(root)
    {
        out.extend(v.videos.iter().map(|x| (v.dir_of(&x.id), None)));
    }
    out
}

const NOT_SET_UP: &str = "the Nox sync is not set up: give the server as \"url\" in the \
     \"nox\" block of settings.json and put a token in <config>/nox-token (mode 0600); \
     see the guide's Nox section";

pub(super) fn connect() -> Result<vodsmith_api::nox::client::Client> {
    vodsmith_api::nox::connect_default()
        .ok_or_else(|| anyhow!(NOT_SET_UP))?
        .map_err(|e| anyhow!("{e}"))
}

/// `vodsmith nox trust`: shows the CA's fingerprint, pins it when the user
/// gave the same one.
fn trust(file: Option<&std::path::Path>, given: Option<&str>, replace: bool) -> Result<()> {
    use vodsmith_api::nox::client;
    let to = vodsmith_api::nox::settings::ca_path()
        .ok_or_else(|| anyhow!("cannot find the config directory"))?;
    if to.is_file() && !replace {
        let fp = client::fingerprint(&std::fs::read(&to)?).map_err(|e| anyhow!("{e}"))?;
        println!("A CA is pinned already ({}):\n  SHA-256 {fp}", to.display());
        println!("  (--replace pins another)");
        return Ok(());
    }
    let pem = match file {
        Some(f) => std::fs::read(f).with_context(|| format!("cannot read {}", f.display()))?,
        None => {
            let url = vodsmith_api::nox::settings::NoxSettings::load()
                .url
                .ok_or_else(|| anyhow!(NOT_SET_UP))?;
            client::fetch_ca_unauthenticated(&url).map_err(|e| {
                anyhow!("{e}\n  get the CA certificate from the server's admin and use --file")
            })?
        }
    };
    let fp = client::fingerprint(&pem).map_err(|e| anyhow!("{e}"))?;
    println!("CA certificate SHA-256 fingerprint:\n  {fp}");
    match given {
        Some(g) if client::same_fingerprint(g, &fp) => {
            client::pin_ca(&pem, &to).map_err(|e| anyhow!("{e}"))?;
            println!("Pinned as {}", to.display());
            Ok(())
        }
        Some(_) => Err(anyhow!(
            "the fingerprint does not match: nothing pinned (someone may be in the way)"
        )),
        None => {
            println!(
                "Check it against the server's, then pin it with --fingerprint {}",
                fp.replace(':', "")
            );
            Ok(())
        }
    }
}

pub fn run(cmd: NoxCmd, common: &Common) -> Result<()> {
    if let NoxCmd::Trust {
        file,
        fingerprint,
        replace,
    } = &cmd
    {
        return trust(file.as_deref(), fingerprint.as_deref(), *replace);
    }
    let client = connect()?;
    let list = SeriesList::load_default()?;
    if let NoxCmd::Link { card } = &cmd {
        let dir = std::path::absolute(
            common
                .project
                .as_deref()
                .ok_or_else(|| anyhow!("give the project with -p"))?,
        )?;
        let c = client.card(card.trim()).map_err(|e| anyhow!("{e}"))?;
        let taken = sync::taken_references(list.root().unwrap_or(&dir), &dir);
        if taken.contains(&c.reference) {
            return Err(anyhow!("{} is linked to another project", c.reference));
        }
        let mut state = sync::load_state(&dir);
        state.link_card(&c.id, &c.reference);
        sync::save_state(&dir, &state).map_err(|e| anyhow!("{e}"))?;
        println!("{} -> {} \"{}\"", dir.display(), c.reference, c.title);
        println!(
            "  `vodsmith youtube prep -p {} --dry-run` shows what the card gives",
            dir.display()
        );
        // Already on YouTube: the card waits for scheduling, as after an
        // upload. Then it is brought up to date below.
        let yt = vodsmith_api::youtube::upload::load_state(&dir);
        if let Some(id) = yt.video_id.as_deref() {
            let privacy = yt
                .remote
                .as_ref()
                .map_or(yt.privacy.as_str(), |r| r.privacy.as_str());
            let text = format!("**Linked** https://youtu.be/{id} ({privacy}), already uploaded");
            if let Err(e) = sync::uploaded(&dir, &text) {
                eprintln!("warning: updating the Nox card failed: {e}");
            }
        }
    }
    let targets: Vec<(PathBuf, Option<String>)> = match &common.project {
        Some(p) => {
            let p = std::path::absolute(p)?;
            let series = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&p))
                .ok()
                .and_then(|pr| pr.metadata.series)
                .and_then(|id| list.get(&id).map(|s| s.name.clone()));
            vec![(p, series)]
        }
        None => videos(&list),
    };
    let mut rows = Vec::new();
    for (dir, series) in targets {
        let project = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&dir))
            .with_context(|| format!("cannot read {}", dir.display()))?;
        let line = match cmd {
            NoxCmd::Status => {
                let state = sync::load_state(&dir);
                if !state.reference.is_empty() {
                    format!("linked {}", state.reference)
                } else {
                    match sync::find_match(&client, &dir, &project, series.as_deref(), list.root())
                        .map_err(|e| anyhow!("{e}"))?
                    {
                        Match::One(c) => format!("would link {} \"{}\"", c.reference, c.title),
                        Match::None => format!(
                            "would create a card in {}",
                            client
                                .names()
                                .column(vodsmith_api::hooks::Stage::ReadyToEdit)
                        ),
                        Match::Many(cs) => format!(
                            "several fit: {}",
                            cs.iter()
                                .map(|c| c.reference.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    }
                }
            }
            NoxCmd::Trust { .. } => unreachable!("handled above"),
            NoxCmd::Sync | NoxCmd::Link { .. } => match sync::sync_project(
                &client,
                &dir,
                &project,
                series.as_deref(),
                list.root(),
                &Event::Refresh,
            ) {
                Ok(r) => {
                    let mut done = r.done.clone();
                    let waiting = vodsmith_api::nox::worker::apply_card_edits(&dir, &r);
                    if let Some(d) = &r.release_from_card {
                        done.push(format!("release date {d} from the card"));
                    }
                    if let Some(s) = &r.subtitle_from_card {
                        done.push(format!("episode title \"{s}\" from the card"));
                    }
                    if let Some(t) = &r.title_from_card {
                        done.push(format!("title \"{t}\" from the card"));
                    }
                    if !waiting.is_empty() {
                        done.push(
                            "(open in the editor: it takes them from the card next time)".into(),
                        );
                    }
                    format!(
                        "{}: {}",
                        r.reference.clone().unwrap_or_else(|| "no card".into()),
                        if done.is_empty() {
                            "up to date".to_string()
                        } else {
                            done.join(", ")
                        }
                    )
                }
                Err(e) => format!("failed: {e}"),
            },
        };
        rows.push(serde_json::json!({ "project": dir.display().to_string(), "result": line }));
        if !common.json {
            println!("{}\t{line}", dir.display());
        }
    }
    if common.json {
        return print_json(&rows);
    }
    Ok(())
}
