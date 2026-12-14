//! Series intro and outro in the editor: what a new episode, the
//! Episode panel's toggles and "Update intro/outro" do. The placing itself is
//! `vodsmith_media::bookends`, one undo step per action; this adds the
//! library lookup, the proxy jobs of a newly added asset and the engine sync.

use vodsmith_core::model::Author;
use vodsmith_media::bookends::{self, Sides};
use vodsmith_media::ingest;
use vodsmith_media::roles::RoleDefaults;

use super::session::OpenProject;
use super::start::SeriesStore;

/// What the Episode panel asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Put the series' clip(s) on the episode.
    Add(Sides),
    /// Take them off (undoable).
    Remove(Sides),
    /// Replace the ones on the episode with the series' current files.
    Update,
}

/// Runs `action` on the open episode. `Ok` carries a line to show.
pub fn run(
    open: &mut OpenProject,
    rt: &tokio::runtime::Handle,
    store: &SeriesStore,
    action: Action,
) -> Result<String, String> {
    let project = open.doc.snapshot().clone();
    let (intro, outro) = bookends::current(&project);
    // Which library outro was used, for the toast.
    let mut used: Option<String> = None;
    let result = match action {
        Action::Remove(sides) => open
            .doc
            .shared()
            .write(Author::User, |s| bookends::remove(s, sides, Author::User)),
        Action::Add(_) | Action::Update => {
            let sides = match action {
                Action::Add(s) => s,
                _ => Sides {
                    intro: !intro.is_empty(),
                    outro: !outro.is_empty(),
                },
            };
            if sides == Sides::default() {
                return Ok("This episode has no intro or outro to update.".to_string());
            }
            let list = store.list().map_err(|e| e.to_string())?;
            let id = project
                .metadata
                .series
                .as_deref()
                .ok_or("this episode is not in a series")?;
            let series = list
                .get(id)
                .cloned()
                .ok_or_else(|| format!("series {id:?} is not in the library"))?;
            // The library outro the series uses through a link.
            let linked = list
                .root()
                .and_then(|r| vodsmith_media::outros::OutroList::load_from(r).ok())
                .and_then(|o| o.linked_for(&series));
            if let Some(l) = &linked {
                used = Some(describe(l));
            }
            // Asking for a side the series has no clip for would only
            // remove one; say what is missing instead.
            if let Action::Add(s) = action {
                if s.outro {
                    match &linked {
                        Some(l) if l.file.is_none() => {
                            return Err(format!(
                                "the outro \"{}\" is not rendered yet: render it on its page \
                                 (library page > Outros)",
                                l.name
                            ));
                        }
                        None if series.outro.is_none() => {
                            return Err(format!(
                                "{} has no outro yet: link one from an outro's page \
                                 (library page > Outros) or choose one in its series window",
                                series.name
                            ));
                        }
                        _ => {}
                    }
                }
                if s.intro && series.intro.is_none() {
                    return Err(format!(
                        "{} has no intro yet: choose one in its series window",
                        series.name
                    ));
                }
            }
            let dir = list
                .dir_of(id)
                .ok_or_else(|| format!("series {id:?} has no folder"))?
                .to_path_buf();
            let defaults = RoleDefaults::load_default().unwrap_or_else(|e| {
                tracing::warn!("cannot read the saved track roles: {e}");
                RoleDefaults::in_memory()
            });
            open.doc.shared().write(Author::User, |s| {
                bookends::apply(
                    s,
                    &dir,
                    &series,
                    linked.as_ref().and_then(|l| l.file.as_deref()),
                    sides,
                    &defaults,
                    Author::User,
                )
            })
        }
    };
    // Also after a failure, like `OpenProject::ingest`.
    open.sync_external();
    let placed = result.map_err(|e| e.to_string())?;
    for it in placed.ingested.iter().filter(|it| it.asset_added) {
        let derived = open
            .doc
            .shared()
            .read(|s| ingest::spawn_derived(&open.jobs, rt, &open.db, s, it));
        let name = it.path.display().to_string();
        rt.spawn(async move {
            match derived.all.await {
                Ok(report) => {
                    for f in report.failures {
                        tracing::warn!("{name}: {f}");
                    }
                }
                Err(e) => tracing::warn!("{name}: background task crashed: {e}"),
            }
        });
    }
    let note = used.map(|u| format!(" (outro: {u})")).unwrap_or_default();
    Ok(match (action, placed.revision) {
        (_, None) => "Nothing to change.".to_string(),
        (Action::Remove(_), _) => "Removed the intro/outro.".to_string(),
        (Action::Update, _) => format!("Updated the intro/outro.{note}"),
        (Action::Add(_), _) => format!("Added the intro/outro.{note}"),
    })
}

/// "EverQuest members, linked to the game" for a toast.
fn describe(l: &vodsmith_media::outros::Linked) -> String {
    let why = match l.via {
        vodsmith_media::outros::Via::Series => "chosen for the series",
        vodsmith_media::outros::Via::Game => "linked to the game",
    };
    let mut s = format!("{}, {why}", l.name);
    if !l.also.is_empty() {
        s.push_str(&format!("; also linked to the game: {}", l.also.join(", ")));
    }
    s
}
