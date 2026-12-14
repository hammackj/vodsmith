//! Keeping a video's Nox card up to date.
//!
//! Each project keeps its link and what was last written in
//! `.vodsmith/nox.json` (not in the project: syncing is not an edit and has
//! no undo). [`sync_project`] links the card (matching, else creating it in
//! Ready To Edit), then brings the title, the description section, the due
//! date, the stage and the cover up to date, writing only what changed.
//! Export comments go through [`Event::Exported`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Project;

use super::client::{Client, NoxError};
use super::rules::{self, CardTitle, Match, Stage};

const STATE_FILE: &str = "nox.json";

/// What a project remembers about its card.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoxState {
    pub card_id: String,
    /// `YT-1185`.
    pub reference: String,
    /// The cover VODsmith uploaded, and the thumbnail file it came from with
    /// its modified time, so a newer thumbnail replaces it.
    pub cover_attachment: Option<String>,
    pub cover_source: Option<(PathBuf, u64)>,
    /// Several cards fit and none was linked: their references.
    pub ambiguous: Vec<String>,
    /// The card's due date as of the last sync, so a date moved on the
    /// board is told from one changed in the project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_seen: Option<String>,
}

impl NoxState {
    /// Links the project to the card `id` (`reference`). A different card
    /// than before starts over: its cover and due date are not the old
    /// card's.
    pub fn link_card(&mut self, id: &str, reference: &str) {
        if self.card_id != id {
            self.cover_attachment = None;
            self.cover_source = None;
            self.due_seen = None;
        }
        self.card_id = id.to_string();
        self.reference = reference.to_string();
        self.ambiguous.clear();
    }
}

fn state_path(dir: &Path) -> PathBuf {
    ProjectPaths::new(dir).state_dir().join(STATE_FILE)
}

pub fn load_state(dir: &Path) -> NoxState {
    std::fs::read(state_path(dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_state(dir: &Path, s: &NoxState) -> Result<(), NoxError> {
    let bytes = serde_json::to_vec_pretty(s).map_err(|e| NoxError::Invalid(e.to_string()))?;
    vodsmith_media::library::write_atomic(&state_path(dir), &bytes)
        .map_err(|e| NoxError::Invalid(e.to_string()))
}

/// What happened, for the stage and the comments.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Only bring the card up to date.
    Refresh,
    /// The stage the video reached.
    Stage(Stage),
    /// An export finished: the comment to add.
    Exported(String),
}

/// What [`sync_project`] did, for the Tasks window and the log.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub reference: Option<String>,
    pub done: Vec<String>,
    /// A release date the card had and the project did not: the caller sets
    /// it (it is an edit).
    pub release_from_card: Option<String>,
    /// Likewise the episode title (subtitle) on the card ("Rocks" in "Rocks -
    /// Made Up Quest - 2"), unless it is a placeholder.
    pub subtitle_from_card: Option<String>,
    /// A short's video still titled `Highlight ...`: its card's title.
    pub title_from_card: Option<String>,
}

/// The references linked by the other projects in `library` (so two videos
/// never take one card).
pub fn taken_references(library: &Path, except: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for top in std::fs::read_dir(library).into_iter().flatten().flatten() {
        let p = top.path();
        dirs.extend(
            std::fs::read_dir(p.join("episodes"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path()),
        );
        if p.file_name().is_some_and(|n| n == "videos") {
            dirs.extend(
                std::fs::read_dir(&p)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path()),
            );
        }
    }
    for d in dirs {
        if d == except {
            continue;
        }
        let s = load_state(&d);
        if !s.reference.is_empty() {
            out.push(s.reference);
        }
    }
    out
}

/// The title a new card gets: the video's, or for an episode without a
/// subtitle yet the `new_card_title` setting (`XXX - <series> - <ep>`).
fn new_card_title(
    names: &super::settings::Names,
    p: &Project,
    series_name: Option<&str>,
) -> String {
    let m = &p.metadata;
    match (series_name, m.episode) {
        (Some(s), Some(ep)) if m.subtitle.as_deref().is_none_or(|x| x.trim().is_empty()) => {
            names.new_card_title(s, ep)
        }
        _ => m.title.trim().to_string(),
    }
}

/// The line for the video on YouTube in the card's section: its link and
/// where it stands (`https://youtu.be/ID (private, publishes Sat 2026-11-08
/// 10:00)`), when the project is uploaded or linked.
pub fn youtube_line(dir: &Path) -> Option<String> {
    let s = crate::youtube::upload::load_state(dir);
    let id = s.video_id.clone()?;
    let (privacy, at) = match &s.remote {
        Some(r) => (r.privacy.clone(), r.publish_at.clone()),
        None => (s.privacy.clone(), s.publish_at.clone()),
    };
    let when = at
        .as_deref()
        .filter(|_| privacy == "private")
        .and_then(|a| a.parse::<jiff::Timestamp>().ok())
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%a %Y-%m-%d %H:%M")
                .to_string()
        });
    Some(match (privacy.as_str(), when) {
        (_, Some(w)) => format!("https://youtu.be/{id} (private, publishes {w})"),
        ("", None) => format!("https://youtu.be/{id}"),
        (p, None) => format!("https://youtu.be/{id} ({p})"),
    })
}

/// Where a short's start is on its episode's timeline, in whole seconds.
fn short_start(src: &vodsmith_media::videos::ShortSource) -> Option<u64> {
    let ep = vodsmith_core::io::load(&ProjectPaths::new(&src.project)).ok()?;
    let s = ep.shorts.iter().find(|s| s.id == src.short)?;
    Some(s.range.start.as_secs_f64().max(0.0) as u64)
}

/// The card of a short's video: among the cards depending on its episode's
/// card, the one giving the short's range. `None` (noted in `report`) when
/// the episode has no card yet or no card fits.
fn find_short_card(
    client: &Client,
    dir: &Path,
    p: &Project,
    src: &vodsmith_media::videos::ShortSource,
    library: Option<&Path>,
    report: &mut Report,
) -> Result<Option<super::client::Card>, NoxError> {
    let episode = load_state(&src.project);
    if episode.card_id.is_empty() {
        report
            .done
            .push("its episode has no card yet: no card for the short".into());
        return Ok(None);
    }
    let ep_card = client.card(&episode.card_id)?;
    let mut cards = Vec::new();
    for (id, _) in &ep_card.depended_on_by {
        let c = client.card(id)?;
        cards.push((
            CardTitle {
                id: c.id,
                reference: c.reference,
                title: c.title,
            },
            c.description,
        ));
    }
    let forms = short_start(src).map(rules::clock_forms).unwrap_or_default();
    let taken = library
        .map(|l| taken_references(l, dir))
        .unwrap_or_default();
    match rules::find_short_card(&cards, &taken, &forms, &p.metadata.title) {
        Match::One(c) => {
            report.done.push(format!("linked {}", c.reference));
            Ok(Some(client.card(&c.id)?))
        }
        Match::None => {
            report
                .done
                .push(format!("no card of {} is this short's", episode.reference));
            Ok(None)
        }
        Match::Many(cs) => {
            let mut state = load_state(dir);
            state.ambiguous = cs.into_iter().map(|c| c.reference).collect();
            save_state(dir, &state)?;
            report.done.push(format!(
                "several cards fit ({}): link one",
                state.ambiguous.join(", ")
            ));
            Ok(None)
        }
    }
}

/// After the video of the project in `dir` went up to YouTube: `comment` on
/// its card, and the card to the processing column labelled with the
/// waiting label (the owner schedules it in Studio), unless it is in one of
/// the owner's columns already. `Ok(false)` when it has no card or Nox is
/// not set up.
pub fn uploaded(dir: &Path, comment: &str) -> Result<bool, NoxError> {
    let id = load_state(dir).card_id;
    if id.is_empty() {
        return Ok(false);
    }
    let Some(client) = super::connect_default() else {
        return Ok(false);
    };
    let client = client?;
    client.comment(&id, comment)?;
    let card = client.card(&id)?;
    let names = client.names();
    if let Some(moves) = rules::after_upload(names, &card.column) {
        if moves {
            client.move_to(&id, names.column(Stage::Processing), &names.stages())?;
        }
        client.relabel(
            &id,
            &[names.waiting_label.as_str()],
            &names.before_upload_labels(),
        )?;
    }
    Ok(true)
}

/// The card the project in `dir` would link: found by the series' name
/// and id (cards say `MLA - 39`) and by the video's title, leaving out
/// the cards other projects of the `library` link.
pub fn find_match(
    client: &Client,
    dir: &Path,
    p: &Project,
    series_name: Option<&str>,
    library: Option<&Path>,
) -> Result<Match, NoxError> {
    let id = p.metadata.series.as_deref().unwrap_or("");
    let names: Vec<&str> = match p.metadata.episode {
        Some(_) => series_name
            .into_iter()
            .chain(Some(id))
            .filter(|s| !s.trim().is_empty())
            .collect(),
        None => Vec::new(),
    };
    let mut cards: Vec<CardTitle> = Vec::new();
    let queries = names
        .iter()
        .map(|s| s.to_string())
        .chain(Some(p.metadata.title.clone()));
    for q in queries.filter(|q| !q.trim().is_empty()) {
        for c in client.search(&q)? {
            if !cards.iter().any(|x| x.id == c.id) {
                cards.push(CardTitle {
                    id: c.id,
                    reference: c.reference,
                    title: c.title,
                });
            }
        }
    }
    let taken = library
        .map(|l| taken_references(l, dir))
        .unwrap_or_default();
    Ok(rules::find_card(
        &cards,
        &taken,
        &names,
        p.metadata.episode,
        &p.metadata.title,
    ))
}

/// Links (or creates) the project's card and brings it up to date. Writes
/// only what differs; `event` may move it and add a comment.
pub fn sync_project(
    client: &Client,
    dir: &Path,
    p: &Project,
    series_name: Option<&str>,
    library: Option<&Path>,
    event: &Event,
) -> Result<Report, NoxError> {
    let mut state = load_state(dir);
    let mut report = Report::default();
    let short = vodsmith_media::videos::short_source(dir);
    let short_to_link = short.as_ref().filter(|_| state.card_id.is_empty());
    let mut card = if let Some(src) = short_to_link {
        // A short's video: its card depends on the episode's card.
        let Some(card) = find_short_card(client, dir, p, src, library, &mut report)? else {
            return Ok(report);
        };
        state.link_card(&card.id, &card.reference);
        save_state(dir, &state)?;
        if p.metadata.release_date.is_none() {
            report.release_from_card = rules::release_from_due(&card.due);
        }
        if rules::is_placeholder_title(&p.metadata.title) && !card.title.trim().is_empty() {
            report.title_from_card = Some(card.title.trim().to_string());
        }
        card
    } else if state.card_id.is_empty() {
        let found = find_match(client, dir, p, series_name, library)?;
        let card = match found {
            Match::One(c) => {
                report.done.push(format!("linked {}", c.reference));
                client.card(&c.id)?
            }
            Match::None => {
                let due = p.metadata.release_date.as_deref().map(rules::due_date);
                let c = client.create(
                    client.names().column(Stage::ReadyToEdit),
                    &new_card_title(client.names(), p, series_name),
                    due.as_deref(),
                )?;
                report.done.push(format!("created {}", c.reference));
                c
            }
            Match::Many(cs) => {
                state.ambiguous = cs.into_iter().map(|c| c.reference).collect();
                save_state(dir, &state)?;
                report.done.push(format!(
                    "several cards fit ({}): link one",
                    state.ambiguous.join(", ")
                ));
                return Ok(report);
            }
        };
        state.link_card(&card.id, &card.reference);
        save_state(dir, &state)?;
        if p.metadata.release_date.is_none() {
            report.release_from_card = rules::release_from_due(&card.due);
        }
        if p.metadata.series.is_some()
            && p.metadata
                .subtitle
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        {
            report.subtitle_from_card = rules::card_subtitle(client.names(), &card.title);
        }
        card
    } else {
        client.card(&state.card_id)?
    };
    report.reference = Some(state.reference.clone());

    let mut fields = serde_json::Map::new();
    let m = &p.metadata;
    let title = rules::card_title(
        &m.title,
        m.subtitle.as_deref(),
        m.series.is_some(),
        &card.title,
    );
    // A short's placeholder title never replaces its card's.
    let placeholder = short.is_some() && rules::is_placeholder_title(&m.title);
    if !title.is_empty() && title != card.title && !placeholder {
        fields.insert("title".into(), json!(title));
        report.done.push("title".into());
    }
    let desc = rules::with_section(
        &card.description,
        &rules::section(
            m.summary.as_deref(),
            &m.description,
            youtube_line(dir).as_deref(),
        ),
    );
    if desc != card.description {
        fields.insert("description".into(), json!(desc));
        report.done.push("description".into());
    }
    // The due date: whichever side changed since the last sync wins; a
    // date moved on the board (or never seen before) comes into the
    // project instead of being written over.
    let mut due_now = card.due.clone();
    if let Some(r) = &m.release_date {
        let from_card = rules::release_from_due(&card.due);
        let same_day = from_card
            .as_deref()
            .is_some_and(|c| c.len() == 10 && r.get(..10) == Some(c));
        if from_card.as_deref() != Some(r.as_str()) {
            let moved = state.due_seen.as_deref() != Some(card.due.as_str());
            if moved && from_card.is_some() && !same_day {
                report.release_from_card = from_card;
            } else {
                let due = rules::due_date(r);
                fields.insert("dueDate".into(), json!(due));
                report.done.push("due date".into());
                due_now = due;
            }
        }
    } else if state.due_seen.as_deref() != Some(card.due.as_str()) {
        // No release date yet: a date first set on the board comes in.
        report.release_from_card = rules::release_from_due(&card.due);
    }
    if !fields.is_empty() {
        client.patch(&card.id, serde_json::Value::Object(fields))?;
    }
    if state.due_seen.as_deref() != Some(due_now.as_str()) {
        state.due_seen = Some(due_now);
        save_state(dir, &state)?;
    }

    if let Some((file, mtime)) = crate::youtube::upload::latest_thumbnail(dir)
        && state.cover_source.as_ref() != Some(&(file.clone(), mtime))
    {
        let att = client.upload(&card.id, &file)?;
        client.set_cover(&card.id, &att)?;
        if let Some(old) = state.cover_attachment.replace(att) {
            // An old cover the owner removed already is fine.
            let _ = client.delete_attachment(&card.id, &old);
        }
        state.cover_source = Some((file, mtime));
        save_state(dir, &state)?;
        report.done.push("cover".into());
    }

    match event {
        Event::Refresh => {}
        Event::Stage(stage) => {
            let names = client.names();
            let to = names.column(*stage);
            if rules::should_move(names, &card.column, *stage) {
                client.move_to(&card.id, to, &names.stages())?;
                card.column = to.to_string();
                report.done.push(format!("moved to {to}"));
            }
        }
        Event::Exported(text) => {
            client.comment(&card.id, text)?;
            report.done.push("export comment".into());
        }
    }
    Ok(report)
}

/// [`sync_project`] for the project in `dir` with [`Event::Refresh`]: its
/// series' name and library looked up.
pub fn sync_dir(client: &Client, dir: &Path) -> Result<Report, NoxError> {
    let project = vodsmith_core::io::load(&ProjectPaths::new(dir))
        .map_err(|e| NoxError::Invalid(format!("{}: {e}", dir.display())))?;
    let list = vodsmith_media::series::SeriesList::for_project(dir).ok();
    let series = project
        .metadata
        .series
        .as_deref()
        .and_then(|id| list.as_ref()?.get(id).map(|s| s.name.clone()));
    let library = list.as_ref().and_then(|l| l.root().map(Path::to_path_buf));
    sync_project(
        client,
        dir,
        &project,
        series.as_deref(),
        library.as_deref(),
        &Event::Refresh,
    )
}
