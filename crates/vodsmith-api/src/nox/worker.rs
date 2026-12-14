//! The Nox sync worker: one thread per process (the editor, the
//! agent's MCP) that brings video cards up to date as things happen, so no
//! edit or export ever waits on the network. Events for one project are
//! merged (the furthest stage and every comment win); a failure is kept for
//! the Tasks window and retried with the next event.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Author;
use vodsmith_core::session::ProjectSession;
use vodsmith_media::series::SeriesList;

use super::client::Client;
use super::sync::{self, Event};

/// What the worker did last for a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub reference: Option<String>,
    /// "title, cover, moved to Editing", "up to date", or the error.
    pub text: String,
    pub failed: bool,
}

#[derive(Default)]
struct Shared {
    status: BTreeMap<PathBuf, Status>,
    /// Edits from a card for a project that was open elsewhere (the
    /// editor): the editor applies them.
    for_open: Vec<(PathBuf, EditCommand)>,
    /// Events sent and not handled yet.
    pending: usize,
}

/// The handle; cloning shares the worker.
#[derive(Clone)]
pub struct NoxWorker {
    tx: Sender<(PathBuf, Event)>,
    shared: Arc<Mutex<Shared>>,
}

impl NoxWorker {
    /// Starts the worker when the sync is set up (a server in the settings
    /// and a token); `None` otherwise (the sync is off). It connects on the
    /// first event.
    pub fn start() -> Option<NoxWorker> {
        if !super::configured() {
            return None;
        }
        let (tx, rx) = channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let s = shared.clone();
        std::thread::Builder::new()
            .name("nox-sync".into())
            .spawn(move || run(&rx, &s))
            .ok()?;
        Some(NoxWorker { tx, shared })
    }

    /// Something happened to the project in `dir`.
    pub fn send(&self, dir: &Path, event: Event) {
        self.lock().pending += 1;
        let _ = self.tx.send((dir.to_path_buf(), event));
    }

    /// Waits up to `limit` for the events sent so far to be handled (a
    /// command that exits right after an export).
    pub fn flush(&self, limit: std::time::Duration) {
        let end = std::time::Instant::now() + limit;
        while self.lock().pending > 0 && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// The last result per project.
    pub fn statuses(&self) -> Vec<(PathBuf, Status)> {
        self.lock()
            .status
            .iter()
            .map(|(p, s)| (p.clone(), s.clone()))
            .collect()
    }

    /// The edits waiting for the project in `dir` (open in this editor).
    pub fn take_edits_for(&self, dir: &Path) -> Vec<EditCommand> {
        let mut g = self.lock();
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut g.for_open)
            .into_iter()
            .partition(|(d, _)| d == dir);
        g.for_open = rest;
        mine.into_iter().map(|(_, c)| c).collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Merges `b` into `a`: comments always go, otherwise the later stage.
fn merge(events: &mut Vec<Event>, e: Event) {
    match e {
        Event::Refresh => {
            if events.is_empty() {
                events.push(Event::Refresh);
            }
        }
        Event::Stage(s) => {
            events.retain(|x| !matches!(x, Event::Refresh | Event::Stage(_)));
            events.insert(0, Event::Stage(s));
        }
        Event::Exported(_) => {
            events.retain(|x| !matches!(x, Event::Refresh));
            events.push(e);
        }
    }
}

fn run(rx: &Receiver<(PathBuf, Event)>, shared: &Mutex<Shared>) {
    let mut client: Option<Client> = None;
    while let Ok(first) = rx.recv() {
        // Everything queued meanwhile, merged per project.
        let mut work: BTreeMap<PathBuf, Vec<Event>> = BTreeMap::new();
        merge(work.entry(first.0).or_default(), first.1);
        let mut taken = 1;
        // A short pause gathers a burst (typing in the Episode panel).
        std::thread::sleep(std::time::Duration::from_millis(500));
        while let Ok((d, e)) = rx.try_recv() {
            merge(work.entry(d).or_default(), e);
            taken += 1;
        }
        for (dir, events) in work {
            let status = sync_one(&mut client, &dir, &events, shared);
            shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .status
                .insert(dir, status);
        }
        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
        g.pending = g.pending.saturating_sub(taken);
    }
}

fn sync_one(
    client: &mut Option<Client>,
    dir: &Path,
    events: &[Event],
    shared: &Mutex<Shared>,
) -> Status {
    let fail = |text: String| Status {
        reference: None,
        text,
        failed: true,
    };
    if client.is_none() {
        match super::connect_default() {
            Some(Ok(c)) => *client = Some(c),
            Some(Err(e)) => return fail(e.to_string()),
            None => return fail("the Nox sync is not set up".into()),
        }
    }
    let c = client.as_ref().expect("connected above");
    let Ok(project) = vodsmith_core::io::load(&ProjectPaths::new(dir)) else {
        return fail(format!("cannot read {}", dir.display()));
    };
    let list = SeriesList::for_project(dir).ok();
    let series_name = project
        .metadata
        .series
        .as_deref()
        .and_then(|id| list.as_ref()?.get(id).map(|s| s.name.clone()));
    let library = list.as_ref().and_then(|l| l.root().map(Path::to_path_buf));
    let mut done = Vec::new();
    let mut reference = None;
    for e in events {
        match sync::sync_project(
            c,
            dir,
            &project,
            series_name.as_deref(),
            library.as_deref(),
            e,
        ) {
            Ok(r) => {
                reference = r.reference.clone().or(reference);
                done.extend(r.done.clone());
                apply_from_card(dir, &r, shared);
            }
            Err(err) => {
                // A dropped connection is made again next time.
                *client = None;
                return Status {
                    reference,
                    text: err.to_string(),
                    failed: true,
                };
            }
        }
    }
    Status {
        reference,
        text: if done.is_empty() {
            "up to date".into()
        } else {
            done.join(", ")
        },
        failed: false,
    }
}

/// The release date and subtitle a card gave: set on the project here when
/// nobody has it open, else handed to the editor that does.
fn apply_from_card(dir: &Path, r: &sync::Report, shared: &Mutex<Shared>) {
    let waiting = apply_card_edits(dir, r);
    if !waiting.is_empty() {
        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
        g.for_open
            .extend(waiting.into_iter().map(|e| (dir.to_path_buf(), e)));
    }
}

/// Sets the release date, subtitle or title a card gave on the project in `dir`
/// when nobody has it open; returns the edits it could not make (it is
/// open elsewhere).
pub fn apply_card_edits(dir: &Path, r: &sync::Report) -> Vec<EditCommand> {
    let mut edits = Vec::new();
    if let Some(d) = &r.release_from_card {
        edits.push(EditCommand::SetReleaseDate {
            date: Some(d.clone()),
        });
    }
    if let Some(t) = &r.title_from_card {
        edits.push(EditCommand::SetMetadata {
            title: Some(t.clone()),
            description: None,
            tags: None,
        });
    }
    if let Some(sub) = &r.subtitle_from_card {
        let list = SeriesList::for_project(dir).ok();
        if let Ok(p) = vodsmith_core::io::load(&ProjectPaths::new(dir)) {
            let series = list.map(|l| l.series).unwrap_or_default();
            edits.push(vodsmith_core::series::set_episode_command(
                &series,
                &p.metadata,
                p.metadata.series.clone(),
                p.metadata.episode,
                Some(sub.clone()),
            ));
        }
    }
    if edits.is_empty() {
        return Vec::new();
    }
    match ProjectSession::open(dir) {
        Ok(mut s) => {
            for e in edits {
                if let Err(err) = s.execute(e, Author::Agent, None, None) {
                    tracing::warn!("nox: {}: {err}", dir.display());
                }
            }
            Vec::new()
        }
        Err(_) => edits,
    }
}

/// One thing a card says that its project does not.
#[derive(Clone, Debug, PartialEq)]
pub struct FromCard {
    /// `title`, `episode title` or `release date`.
    pub what: &'static str,
    pub project: String,
    pub card: String,
    pub edit: EditCommand,
}

/// What the card of the project in `dir` says differently, as edits: an
/// episode's subtitle (unless the card's is a placeholder), a short's or
/// standalone video's title, and the release date (the card's day with no
/// time keeps the project's time that day). The card wins: this is for
/// getting a video ready from its card.
pub fn from_card(
    names: &super::settings::Names,
    dir: &Path,
    card: &super::client::Card,
    p: &vodsmith_core::model::Project,
) -> Vec<FromCard> {
    let m = &p.metadata;
    let mut out = Vec::new();
    if m.series.is_some() {
        if let Some(sub) = super::rules::card_subtitle(names, &card.title)
            && m.subtitle.as_deref().map(str::trim) != Some(sub.as_str())
        {
            let series = SeriesList::for_project(dir)
                .map(|l| l.series)
                .unwrap_or_default();
            out.push(FromCard {
                what: "episode title",
                project: m.subtitle.clone().unwrap_or_default(),
                card: sub.clone(),
                edit: vodsmith_core::series::set_episode_command(
                    &series,
                    m,
                    m.series.clone(),
                    m.episode,
                    Some(sub),
                ),
            });
        }
    } else {
        let t = card.title.trim();
        if !t.is_empty() && t != m.title.trim() {
            out.push(FromCard {
                what: "title",
                project: m.title.clone(),
                card: t.to_string(),
                edit: EditCommand::SetMetadata {
                    title: Some(t.to_string()),
                    description: None,
                    tags: None,
                },
            });
        }
    }
    if let Some(r) = super::rules::release_from_due(&card.due) {
        let mine = m.release_date.clone().unwrap_or_default();
        let same_day = r.len() == 10 && mine.get(..10) == Some(r.as_str());
        if mine != r && !same_day {
            out.push(FromCard {
                what: "release date",
                project: mine,
                card: r.clone(),
                edit: EditCommand::SetReleaseDate { date: Some(r) },
            });
        }
    }
    out
}

static GLOBAL: std::sync::OnceLock<Option<NoxWorker>> = std::sync::OnceLock::new();

/// This process's worker, started on first use; `None` when the sync is
/// not set up.
pub fn global() -> Option<&'static NoxWorker> {
    GLOBAL.get_or_init(NoxWorker::start).as_ref()
}

/// Waits (up to 30 s) for this process's worker to send what it was given,
/// when it was started: for commands that exit right after.
pub fn flush() {
    if let Some(Some(w)) = GLOBAL.get() {
        w.flush(std::time::Duration::from_secs(30));
    }
}

/// Tells this process's worker that `event` happened to the project in
/// `dir` (nothing when the sync is off).
pub fn notify(dir: &Path, event: Event) {
    if let Some(w) = global() {
        w.send(dir, event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nox::rules::Stage;

    #[test]
    fn events_merge_to_the_last_stage_and_every_comment() {
        let mut v = Vec::new();
        merge(&mut v, Event::Refresh);
        merge(&mut v, Event::Stage(Stage::ReadyToEdit));
        merge(&mut v, Event::Exported("a".into()));
        merge(&mut v, Event::Stage(Stage::Processing));
        merge(&mut v, Event::Refresh);
        assert_eq!(
            v,
            [Event::Stage(Stage::Processing), Event::Exported("a".into())]
        );
    }
}
