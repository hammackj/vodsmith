//! Series intro and outro: places the series'
//! intro clip at the start of an episode and the outro at the end, replaces
//! them after the series asset changed, or takes them off.
//!
//! The clips are ordinary clips placed with the ingest path (so the asset,
//! tracks and link groups are the usual ones); the project only remembers
//! which clips they are (`Project::bookends`). A call is one `Batch`, so it
//! is one undo step. The proxies and waveforms of a newly added asset are the
//! caller's to queue, like after `vodsmith add` (see [`Placed::ingested`]).

use std::path::{Path, PathBuf};

use vodsmith_core::edit::{EditCommand, join_transitions};
use vodsmith_core::model::{AudioRole, Author, BookendTransition, ClipId, Project};
use vodsmith_core::series::Series;
use vodsmith_core::session::{ProjectSession, SessionError};

use crate::error::MediaError;
use crate::ingest::{self, IngestError, IngestOptions, Ingested, Prepared};
use crate::roles::RoleDefaults;
use crate::series_assets::AssetKind;

/// Which of the two to act on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sides {
    pub intro: bool,
    pub outro: bool,
}

impl Sides {
    pub const BOTH: Sides = Sides {
        intro: true,
        outro: true,
    };
    pub const INTRO: Sides = Sides {
        intro: true,
        outro: false,
    };
    pub const OUTRO: Sides = Sides {
        intro: false,
        outro: true,
    };
}

/// What a call did.
#[derive(Debug, Default)]
pub struct Placed {
    /// The recordings that were placed (queue `spawn_derived` for the ones
    /// with `asset_added`).
    pub ingested: Vec<Ingested>,
    /// Things worth telling the user.
    pub notes: Vec<String>,
    /// The revision after the edit, `None` when nothing changed.
    pub revision: Option<u64>,
}

/// The intro and outro clips of the project that still exist.
pub fn current(p: &Project) -> (Vec<ClipId>, Vec<ClipId>) {
    let live = |ids: &[ClipId]| {
        ids.iter()
            .copied()
            .filter(|id| p.clip(*id).is_some())
            .collect::<Vec<_>>()
    };
    (live(&p.bookends.intro), live(&p.bookends.outro))
}

/// Where the series keeps the named video asset.
pub fn asset_path(series_dir: &Path, name: &str) -> Result<PathBuf, MediaError> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(MediaError::Invalid(format!(
            "{name:?} is not a series video asset name"
        )));
    }
    let path = series_dir.join(AssetKind::Video.relative(name));
    if !path.is_file() {
        return Err(MediaError::Invalid(format!(
            "the series video asset {name:?} does not exist (add it in the series Assets tab)"
        )));
    }
    Ok(path)
}

enum Change {
    Keep,
    Remove,
    Replace(Box<Prepared>, Vec<AudioRole>),
}

/// Puts the series' intro and/or outro on the episode: any that are there
/// already are removed first (ripple), then the series' current ones are
/// placed. `linked_outro` is the current render of the library outro the
/// series uses through a link (`outros::OutroList::linked_for`);
/// when given it is the outro, else the series' own outro file. A side with
/// nothing to place is only removed. One undo step.
pub fn apply(
    session: &mut ProjectSession,
    series_dir: &Path,
    series: &Series,
    linked_outro: Option<&Path>,
    sides: Sides,
    defaults: &RoleDefaults,
    author: Author,
) -> Result<Placed, IngestError> {
    // `music`: the outro's one audio stream is its music (a library
    // outro's render, or a finished outro file), so it goes on the Music
    // track rather than Mix, which episodes often keep muted.
    let prepare = |path: Option<PathBuf>, music: bool| -> Result<Change, IngestError> {
        match path {
            None => Ok(Change::Remove),
            Some(path) => {
                let prepared = ingest::prepare(&path)?;
                let roles = if music && prepared.probe.audio.len() == 1 {
                    vec![AudioRole::Music]
                } else {
                    defaults.suggest(&prepared.probe)
                };
                Ok(Change::Replace(Box::new(prepared), roles))
            }
        }
    };
    let named = |name: &Option<String>| {
        name.as_deref()
            .map(|n| asset_path(series_dir, n))
            .transpose()
    };
    let intro = if sides.intro {
        prepare(named(&series.intro)?, false)?
    } else {
        Change::Keep
    };
    let outro = if sides.outro {
        let path = match linked_outro {
            Some(p) => Some(p.to_path_buf()),
            None => named(&series.outro)?,
        };
        prepare(path, true)?
    } else {
        Change::Keep
    };
    run(session, intro, outro, series.intro_transition, author)
}

/// Takes the intro and/or outro off the episode (ripple, one undo step).
pub fn remove(
    session: &mut ProjectSession,
    sides: Sides,
    author: Author,
) -> Result<Placed, IngestError> {
    let pick = |on| if on { Change::Remove } else { Change::Keep };
    let transition = session.project().bookends.transition;
    run(
        session,
        pick(sides.intro),
        pick(sides.outro),
        transition,
        author,
    )
}

fn run(
    session: &mut ProjectSession,
    intro: Change,
    outro: Change,
    transition: Option<BookendTransition>,
    author: Author,
) -> Result<Placed, IngestError> {
    let opts = IngestOptions {
        only_roles: None,
        author,
    };
    let mut work = session.project().clone();
    let mut cmds: Vec<EditCommand> = Vec::new();
    let mut placed = Placed::default();
    let (mut intro_ids, mut outro_ids) = current(&work);

    fn push(
        work: &mut Project,
        cmds: &mut Vec<EditCommand>,
        cmd: EditCommand,
    ) -> Result<(), IngestError> {
        cmd.clone().apply(work).map_err(SessionError::from)?;
        cmds.push(cmd);
        Ok(())
    }
    // Sets the record unless it already says that.
    fn record(
        work: &mut Project,
        cmds: &mut Vec<EditCommand>,
        intro: &[ClipId],
        outro: &[ClipId],
        transition: Option<BookendTransition>,
    ) -> Result<(), IngestError> {
        let b = &work.bookends;
        if b.intro == intro && b.outro == outro && b.transition == transition {
            return Ok(());
        }
        let cmd = EditCommand::SetBookends {
            intro: intro.to_vec(),
            outro: outro.to_vec(),
            transition,
        };
        push(work, cmds, cmd)
    }

    // Take the old ones off.
    for (change, ids) in [(&intro, &mut intro_ids), (&outro, &mut outro_ids)] {
        if !matches!(change, Change::Keep) && !ids.is_empty() {
            push(
                &mut work,
                &mut cmds,
                EditCommand::RippleDeleteClips { ids: ids.clone() },
            )?;
            ids.clear();
        }
    }
    let wants_place = matches!(intro, Change::Replace(..)) || matches!(outro, Change::Replace(..));
    // While placing, nothing is the outro yet: footage goes at the very end.
    if wants_place {
        record(&mut work, &mut cmds, &[], &[], None)?;
    }

    if let Change::Replace(prepared, roles) = &intro {
        // Footage already there moves right to make room at the start.
        let at_start = !work.clips.is_empty();
        if at_start {
            let fps = work.settings.fps;
            let len = fps.frame_to_ns(fps.ns_to_frame_floor(prepared.probe.duration));
            push(
                &mut work,
                &mut cmds,
                EditCommand::InsertGap {
                    at: vodsmith_core::time::Ns::ZERO,
                    len,
                },
            )?;
        }
        let it = ingest::plan_into(&mut work, &mut cmds, prepared, roles, &opts)?;
        if at_start {
            push(
                &mut work,
                &mut cmds,
                EditCommand::MoveClips {
                    ids: it.clips.clone(),
                    delta: vodsmith_core::time::Ns(-it.start.0),
                    to_track: None,
                },
            )?;
        }
        intro_ids = it.clips.clone();
        placed.notes.extend(it.notes.iter().cloned());
        placed.ingested.push(it);
    }
    if let Change::Replace(prepared, roles) = &outro {
        // The file may be in the project already with other roles (an
        // outro appended before its music went to the Music track): a reused
        // asset keeps its roles, so set them first.
        if let Some(a) = work
            .assets
            .iter()
            .find(|a| a.cache_key == prepared.key)
            .filter(|a| a.audio.iter().map(|s| s.role).ne(roles.iter().copied()))
        {
            let cmd = EditCommand::SetAssetRoles {
                asset: a.id,
                roles: a
                    .audio
                    .iter()
                    .zip(roles.iter())
                    .map(|(s, r)| (s.index, *r))
                    .collect(),
            };
            push(&mut work, &mut cmds, cmd)?;
        }
        let it = ingest::plan_into(&mut work, &mut cmds, prepared, roles, &opts)?;
        outro_ids = it.clips.clone();
        placed.notes.extend(it.notes.iter().cloned());
        placed.ingested.push(it);
    }

    let transition = if wants_place {
        transition
    } else {
        work.bookends.transition
    };
    record(&mut work, &mut cmds, &intro_ids, &outro_ids, transition)?;
    for cmd in join_transitions(&work) {
        push(&mut work, &mut cmds, cmd)?;
    }
    if cmds.is_empty() {
        placed.notes.push("nothing to change".into());
        return Ok(placed);
    }
    let label = match (&intro, &outro) {
        (Change::Replace(..), Change::Replace(..)) => "Place intro and outro",
        (Change::Replace(..), _) => "Place intro",
        (_, Change::Replace(..)) => "Place outro",
        _ => "Remove intro and outro",
    };
    let group = session.begin_group(author, label);
    let result = session.execute(EditCommand::Batch { commands: cmds }, author, None, None);
    session.end_group(group);
    let out = result?;
    for it in &mut placed.ingested {
        it.revision = out.revision;
    }
    placed.revision = Some(out.revision);
    Ok(placed)
}
