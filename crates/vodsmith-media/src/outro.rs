//! The outro project: the member credit-roll outro
//! as one VODsmith project at the top of the library (`<library>/outro/`),
//! shared by every video. It is rendered once (a month) to the shared outro
//! file (`<library>/outro/outro.mp4`), which "Append outro" and new episodes
//! use for any series that names no outro of its own: the way a
//! Kdenlive outro is often rendered standalone and appended to each video.
//!
//! A new outro project is 3840x2160 at 60 fps (4K60, the default YouTube master size)
//! with the Kdenlive outro's layers: V1 footage (empty until a take is
//! added), O1 the credit roll, O2 "Thank You / For Watching!" fading in over
//! 1.25 s, and A1 the music at -26.02 dB (5 %), judged against the speech in
//! the main video. The footage's game audio goes to a muted track. The
//! members exports it was built from are kept in its `members/` folder; the
//! roll is drawn from the newest one.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use vodsmith_core::edit::{EditCommand, Executor};
use vodsmith_core::io::{self, ProjectPaths};
use vodsmith_core::model::{AudioRole, Author, Project, ProjectSettings, TrackId, TrackKind};
use vodsmith_core::textblock::{FontSource, Roll, Shadow, TextBlock, TextLine, TextStyle};
use vodsmith_core::time::{FrameRate, Ns, Range};

use crate::error::{MediaError, Result};
use crate::{members, roll, textblock};

/// The folder name of the first version's outro project in a series.
const LEGACY_DIR: &str = "outro";
/// The file in `.vodsmith/` that marks a project as the outro project.
const MARKER: &str = "outro-project";
/// Its length: the Kdenlive outro's 30 s.
pub const SECS: i64 = 30;
/// The music's gain: -26.02 dB, 5 % amplitude.
pub const MUSIC_GAIN: f64 = 0.05;

/// The project folder of the outro in `outro_dir` (`<library>/outros/<id>`).
pub fn project_of(outro_dir: &Path) -> PathBuf {
    outro_dir.join("project")
}

/// The outro folder a project belongs to (its parent, holding the outro's
/// record), or the project folder itself for an older outro project.
pub fn outro_root(project_dir: &Path) -> PathBuf {
    match project_dir.parent() {
        Some(p) if crate::outros::record_file(p).is_file() => p.to_path_buf(),
        _ => project_dir.to_path_buf(),
    }
}

/// Whether `dir` is the outro project (its marker; or, for one made by the
/// first version, an `outro` folder in a series).
pub fn is_outro_project(dir: &Path) -> bool {
    if ProjectPaths::new(dir).state_dir().join(MARKER).is_file() {
        return true;
    }
    dir.file_name().is_some_and(|n| n == LEGACY_DIR)
        && dir
            .parent()
            .is_some_and(|s| crate::series::series_file(s).is_file())
}

/// Where the outro keeps the members exports its roll was built from.
pub fn members_dir(project_dir: &Path) -> PathBuf {
    outro_root(project_dir).join("members")
}

/// The folder a members export is kept in for the project in
/// `project_dir`: the outro project's own, else its series' `assets/members`.
pub fn keep_dir(project_dir: &Path, series_dir: Option<&Path>) -> Option<PathBuf> {
    if is_outro_project(project_dir) {
        return Some(members_dir(project_dir));
    }
    series_dir.map(|s| s.join("assets").join("members"))
}

/// The newest members export in `dir`, if any.
pub fn latest_members_csv(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("csv")))
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

/// "Thank You / For Watching!": TikTok Sans bold 92, white, the outro's
/// outline and shadow, line step +6.
pub fn thank_you_block() -> TextBlock {
    let style = TextStyle {
        font: FontSource::Family(crate::members::default_family()),
        weight: 700,
        size: 92.0,
        colour: [255, 255, 255, 255],
        tracking: 0.0,
        outline: Some((2.0, [0, 0, 0, 190])),
        shadow: Some(Shadow {
            offset: (3.0, 4.0),
            blur: 14.0,
            colour: [0, 0, 0, 0xc8],
        }),
    };
    let advance = 92.0 * 1.2 + 6.0;
    TextBlock {
        styles: vec![style],
        lines: ["Thank You", "For Watching!"]
            .iter()
            .map(|t| TextLine {
                text: (*t).to_string(),
                style: 0,
                before: 0.0,
                advance,
            })
            .collect(),
        bottom: 0.0,
    }
}

/// The tracks of a new outro project, in place of the defaults.
fn set_tracks(p: &mut Project) {
    let named = |p: &mut Project, kind, role: Option<AudioRole>, name: &str| {
        if let Some(t) = p
            .tracks
            .iter_mut()
            .find(|t| t.kind == kind && (role.is_none() || t.role == role))
        {
            t.name = name.to_string();
        }
    };
    named(p, TrackKind::Video, None, "V1 Footage");
    named(p, TrackKind::Overlay, None, "O1 Credit roll");
    if let Some(t) = p.tracks.iter_mut().find(|t| t.role == Some(AudioRole::Mic)) {
        t.role = Some(AudioRole::Music);
        t.name = "A1 Music".into();
        t.gain = MUSIC_GAIN;
    }
    if let Some(t) = p
        .tracks
        .iter_mut()
        .find(|t| t.role == Some(AudioRole::Game))
    {
        // The footage's game audio is not in the outro's mix.
        t.name = "A2 Game (muted)".into();
        t.muted = true;
    }
}

fn run(p: &mut Project, cmd: EditCommand) -> Result<()> {
    Executor::execute(p, cmd, Author::User)
        .map(|_| ())
        .map_err(|e| MediaError::Invalid(e.to_string()))
}

/// Creates the outro project in `dir` (normally [`project_dir`] of the
/// library). The roll is drawn from `csv` (a members export, kept in the
/// project's `members/`) or else the newest export already kept there.
/// `progress` follows the roll's frames. Returns the project's paths and
/// what was skipped (a missing font, no export yet).
pub fn create(
    dir: &Path,
    csv: Option<&Path>,
    progress: &(dyn Fn(f32) + Sync),
    cancel: &AtomicBool,
) -> Result<(ProjectPaths, Vec<String>)> {
    create_sized(
        dir,
        csv,
        (3840, 2160),
        FrameRate::new(60, 1),
        progress,
        cancel,
    )
}

/// [`create`] at another size and frame rate (tests draw a small one).
pub fn create_sized(
    dir: &Path,
    csv: Option<&Path>,
    (w, h): (u32, u32),
    fps: FrameRate,
    progress: &(dyn Fn(f32) + Sync),
    cancel: &AtomicBool,
) -> Result<(ProjectPaths, Vec<String>)> {
    let mut settings = ProjectSettings::new(fps, w, h);
    settings.explicit = true;
    // Read the export before anything is written, so a bad file leaves no
    // half-made project behind.
    let list = csv.map(members::read).transpose()?;
    let (mut p, paths) =
        io::create(dir, settings).map_err(|e| MediaError::Invalid(e.to_string()))?;
    let marker = paths.state_dir().join(MARKER);
    std::fs::create_dir_all(paths.state_dir()).map_err(|e| MediaError::io(&marker, e))?;
    std::fs::write(&marker, "").map_err(|e| MediaError::io(&marker, e))?;
    if let Some(csv) = csv {
        members::keep_in(&members_dir(dir), csv)?;
    }
    let mut warnings = Vec::new();
    set_tracks(&mut p);
    let index = p
        .tracks
        .iter()
        .rposition(|t| t.kind == TrackKind::Overlay)
        .map_or(0, |i| i + 1);
    run(
        &mut p,
        EditCommand::AddTrack {
            kind: TrackKind::Overlay,
            name: "O2 Thank you".into(),
            role: None,
            index: Some(index),
        },
    )?;
    let overlays: Vec<TrackId> = p
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Overlay)
        .map(|t| t.id)
        .collect();
    let (roll_track, text_track) = (overlays[0], overlays[1]);
    let range = Range::new(Ns::ZERO, Ns(SECS * 1_000_000_000));

    // The thank-you, top at 700 (1080p units), fading in over 1.25 s.
    let block = thank_you_block();
    let mut fonts = textblock::FontCache::default();
    let (png, ws) = textblock::cached_png(&paths, &block, w, h, &mut fonts)?;
    warnings.extend(ws);
    let next = p.next_id;
    run(
        &mut p,
        EditCommand::AddText {
            track: text_track,
            range,
            text: block,
            image: png.to_string_lossy().into_owned(),
            y: 700.0 / 1080.0,
        },
    )?;
    run(
        &mut p,
        EditCommand::SetClipFades {
            clips: vec![vodsmith_core::model::ClipId(next)],
            fade_in: Some(Ns(1_250_000_000)),
            fade_out: None,
        },
    )?;

    // The roll, from the export given or the newest one kept.
    let list = match list {
        Some(l) => Some(l),
        None => latest_members_csv(&members_dir(dir))
            .map(|c| members::read(&c))
            .transpose()?,
    };
    match list {
        Some(list) => {
            let sections = members::sections(&[(None, list)]);
            let frames = (SECS * i64::from(fps.num) / i64::from(fps.den)) as u32;
            let r = members::roll(&sections, &members::RollStyle::default(), frames);
            let dir = roll::frames_dir(&paths, &r, w, h, fps);
            warnings.extend(roll::render_frames(&r, w, h, &dir, progress, cancel)?);
            warnings.extend(roll::speed_warning(&r, fps));
            run(
                &mut p,
                EditCommand::AddRoll {
                    track: roll_track,
                    range,
                    roll: r,
                    image: roll::pattern_path(&dir),
                },
            )?;
        }
        None => warnings.push(
            "no members export yet, so there is no credit roll: add it with \
             Edit > Text and outro > Credit roll from members"
                .into(),
        ),
    }
    p.metadata.title = "Outro".into();
    io::save(&p, &paths).map_err(|e| MediaError::Invalid(e.to_string()))?;
    warnings.dedup();
    Ok((paths, warnings))
}

/// Where a render of the outro project in `project_dir` goes: the outro's
/// `renders/outro-<date>.mp4` (every render is kept).
pub fn render_path(project_dir: &Path) -> PathBuf {
    outro_root(project_dir)
        .join("renders")
        .join(render_name(&today()))
}

/// After an outro render: makes `rendered` the outro's current render
/// (`<outro>/outro.mp4`, replaced atomically), which the videos linked to it
/// use, and, when `copy_to` is given, also copies it there under its own name
/// (e.g. a folder that keeps finished masters). Returns the
/// current file.
pub fn use_as_current(
    project_dir: &Path,
    rendered: &Path,
    copy_to: Option<&Path>,
) -> Result<PathBuf> {
    let copy_atomic = |to: &Path| crate::library::copy_atomic(rendered, to);
    let shared = outro_root(project_dir).join(crate::outros::CURRENT);
    copy_atomic(&shared)?;
    // The card's picture; a render without one still counts.
    if let Err(e) = make_cover(&outro_root(project_dir)) {
        tracing::warn!("outro cover: {e}");
    }
    if let Some(folder) = copy_to {
        std::fs::create_dir_all(folder).map_err(|e| MediaError::io(folder, e))?;
        let name = rendered
            .file_name()
            .ok_or_else(|| MediaError::Invalid(format!("{} is not a file", rendered.display())))?;
        copy_atomic(&folder.join(name))?;
    }
    Ok(shared)
}

/// The card picture of the outro in `outro_dir`: `cover.jpg`, the frame from
/// the middle of its current render.
pub fn cover_path(outro_dir: &Path) -> PathBuf {
    outro_dir.join("cover.jpg")
}

/// Draws [`cover_path`] from the current render.
pub fn make_cover(outro_dir: &Path) -> Result<PathBuf> {
    let video = outro_dir.join(crate::outros::CURRENT);
    let probe = crate::probe::probe(&video)?;
    let mid = Ns(probe.duration.0 / 2);
    let frame = crate::thumb::candidates::FrameGrabber::open(&video)?.grab(mid)?;
    let (jpg, _, _) = crate::framegrab::png_to_jpg(&frame.png, 90)?;
    let out = cover_path(outro_dir);
    crate::library::write_atomic(&out, &jpg)?;
    Ok(out)
}

/// What a take is used as on the outro project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Take {
    /// The picture behind the roll: on the footage track, its sound left out
    /// (the outro's mix is the music).
    Footage,
    /// The music: on the music track, at the track's -26 dB.
    Music,
}

/// Puts `file` on the outro project in `project_dir` as its footage or its
/// music: the old one comes off, the new one starts at 0 and is cut to the
/// outro's length (the roll's frames, else [`SECS`]). One undo step. Fails
/// when the project is open in an editor (do it there instead).
pub fn use_take(project_dir: &Path, file: &Path, take: Take) -> Result<String> {
    use crate::ingest::{self, IngestOptions};
    use vodsmith_core::edit::Edge;
    use vodsmith_core::session::ProjectSession;

    let mut session =
        ProjectSession::open(project_dir).map_err(|e| MediaError::Invalid(e.to_string()))?;
    let prepared = ingest::prepare(file).map_err(|e| MediaError::Invalid(e.to_string()))?;
    let mut work = session.project().clone();
    let fps = work.settings.fps;
    let len = work
        .clips
        .iter()
        .find_map(|c| match &c.content {
            vodsmith_core::model::ClipContent::Image { roll: Some(_), .. } => Some(c.duration),
            _ => None,
        })
        .unwrap_or(Ns(SECS * 1_000_000_000));
    let (kind, role) = match take {
        Take::Footage => (TrackKind::Video, None),
        Take::Music => (TrackKind::Audio, Some(AudioRole::Music)),
    };
    let target = work
        .tracks
        .iter()
        .find(|t| t.kind == kind && (role.is_none() || t.role == role))
        .map(|t| t.id)
        .ok_or_else(|| MediaError::Invalid("the outro project has no such track".into()))?;
    // The old take, with what is linked to it.
    let mut old: Vec<vodsmith_core::model::ClipId> = Vec::new();
    for c in work.clips.iter().filter(|c| c.track == target) {
        old.push(c.id);
        if let Some(g) = c.link_group {
            old.extend(
                work.clips
                    .iter()
                    .filter(|o| o.link_group == Some(g))
                    .map(|o| o.id),
            );
        }
    }
    old.sort();
    old.dedup();
    let mut cmds: Vec<EditCommand> = Vec::new();
    fn push(work: &mut Project, cmds: &mut Vec<EditCommand>, cmd: EditCommand) -> Result<()> {
        cmd.clone()
            .apply(work)
            .map_err(|e| MediaError::Invalid(e.to_string()))?;
        cmds.push(cmd);
        Ok(())
    }
    if !old.is_empty() {
        push(&mut work, &mut cmds, EditCommand::RemoveClips { ids: old })?;
    }
    // Footage: no sound; music: every stream on the music track.
    let streams = prepared.probe.audio.len();
    let roles = match take {
        Take::Footage => vec![AudioRole::Unused; streams],
        Take::Music => vec![AudioRole::Music; streams],
    };
    let opts = IngestOptions {
        only_roles: match take {
            Take::Footage => Some(Vec::new()),
            Take::Music => Some(vec![AudioRole::Music]),
        },
        author: Author::User,
    };
    let mut planned = Vec::new();
    let it = ingest::plan_into(&mut work, &mut planned, &prepared, &roles, &opts)
        .map_err(|e| MediaError::Invalid(e.to_string()))?;
    cmds.extend(planned);
    let ids: Vec<_> = it
        .clips
        .iter()
        .copied()
        .filter(|id| match take {
            Take::Footage => true,
            Take::Music => work.clip(*id).is_some_and(|c| c.track == target),
        })
        .collect();
    let others: Vec<_> = it
        .clips
        .iter()
        .copied()
        .filter(|id| !ids.contains(id))
        .collect();
    if !others.is_empty() {
        push(
            &mut work,
            &mut cmds,
            EditCommand::RemoveClips { ids: others },
        )?;
    }
    let start = ids
        .iter()
        .filter_map(|id| work.clip(*id))
        .map(|c| c.timeline_start)
        .min()
        .unwrap_or(Ns::ZERO);
    if start.0 > 0 {
        push(
            &mut work,
            &mut cmds,
            EditCommand::MoveClips {
                ids: ids.clone(),
                delta: Ns(-start.0),
                to_track: None,
            },
        )?;
    }
    let end = fps.snap(len);
    for id in &ids {
        if work.clip(*id).is_some_and(|c| c.timeline_end() > end) {
            push(
                &mut work,
                &mut cmds,
                EditCommand::Trim {
                    clip: *id,
                    edge: Edge::Out,
                    to: end,
                    ripple: false,
                },
            )?;
        }
    }
    session
        .execute(
            EditCommand::Batch { commands: cmds },
            Author::User,
            None,
            None,
        )
        .map_err(|e| MediaError::Invalid(e.to_string()))?;
    session.close();
    Ok(file
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned()))
}

/// What a credit roll from a members export is: members per tier and how
/// it scrolls (for the CLI, the API and the agent).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct RollReport {
    /// `(tier, members)`, highest price first.
    pub tiers: Vec<(String, usize)>,
    pub members: usize,
    /// The roll's height in the project's pixels.
    pub height_px: f64,
    /// The project's pixels per second.
    pub px_per_s: f64,
    /// Seconds a name is on screen.
    pub name_secs: f64,
    pub warnings: Vec<String>,
}

/// The report of `roll` in a project `height` pixels tall at `fps`.
pub fn report_of(roll: &Roll, height: u32, fps: FrameRate, warnings: Vec<String>) -> RollReport {
    let k = f64::from(height) / vodsmith_core::textblock::REFERENCE_HEIGHT;
    let st = roll.stats(fps);
    // Tier headers are the `—  TIER  —` lines; names follow each.
    let mut tiers: Vec<(String, usize)> = Vec::new();
    for l in &roll.block.lines {
        let t = l.text.trim();
        if let Some(name) = t
            .strip_prefix('\u{2014}')
            .and_then(|r| r.strip_suffix('\u{2014}'))
        {
            tiers.push((name.trim().to_string(), 0));
        } else if l.style == 3
            && let Some(last) = tiers.last_mut()
        {
            last.1 += 1;
        }
    }
    RollReport {
        members: tiers.iter().map(|t| t.1).sum(),
        tiers,
        height_px: st.height * k,
        px_per_s: st.speed * k,
        name_secs: st.name_secs,
        warnings,
    }
}

/// The edit that puts the members of `csv` on `project`'s credit roll, and
/// its report. The export is first kept in the folder `keep` (when given;
/// see [`keep_dir`]). An
/// existing roll keeps its window, length and look and only that clip
/// changes; without one a [`SECS`] roll is added at `at`. Draws the frames
/// (`progress`, `cancel`); call it off the UI thread.
pub fn members_command(
    project: &Project,
    paths: &ProjectPaths,
    keep: Option<&Path>,
    csv: &Path,
    at: Ns,
    progress: &(dyn Fn(f32) + Sync),
    cancel: &AtomicBool,
) -> Result<(EditCommand, RollReport)> {
    let source = match keep {
        Some(dir) => members::keep_in(dir, csv)?,
        None => csv.to_path_buf(),
    };
    let list = members::read(&source)?;
    let sections = members::sections(&[(None, list)]);
    if sections.iter().all(|s| s.count() == 0) {
        return Err(MediaError::Invalid("the export lists no members".into()));
    }
    let fps = project.settings.fps;
    let (w, h) = (project.settings.width, project.settings.height);
    let frames = (SECS * i64::from(fps.num) / i64::from(fps.den.max(1))) as u32;
    let mut r = members::roll(&sections, &members::RollStyle::default(), frames);
    let existing = project.clips.iter().find_map(|c| match &c.content {
        vodsmith_core::model::ClipContent::Image {
            roll: Some(old), ..
        } => Some((c.id, old)),
        _ => None,
    });
    if let Some((_, old)) = existing {
        r.window = old.window;
        r.frames = old.frames;
        if old.block.styles.len() == r.block.styles.len() {
            r.block.styles = old.block.styles.clone();
        }
    }
    let dir = roll::frames_dir(paths, &r, w, h, fps);
    let mut warnings = roll::render_frames(&r, w, h, &dir, progress, cancel)?;
    warnings.extend(roll::speed_warning(&r, fps));
    let image = roll::pattern_path(&dir);
    let report = report_of(&r, h, fps, warnings);
    let cmd = match existing {
        Some((id, _)) => EditCommand::EditRoll {
            clip: id,
            roll: r,
            image,
        },
        None => vodsmith_core::overlay::add_roll_command(
            project,
            Range::new(at, at + Ns(SECS * 1_000_000_000)),
            r,
            image,
        ),
    };
    Ok((cmd, report))
}

/// The report of the project's credit roll, if it has one.
pub fn roll_report(project: &Project) -> Option<RollReport> {
    project.clips.iter().find_map(|c| match &c.content {
        vodsmith_core::model::ClipContent::Image { roll: Some(r), .. } => Some(report_of(
            r,
            project.settings.height,
            project.settings.fps,
            roll::speed_warning(r, project.settings.fps)
                .into_iter()
                .collect(),
        )),
        _ => None,
    })
}

/// Today's date (UTC) as `YYYY-MM-DD`, for a render's name.
pub fn today() -> String {
    date_of_days(vodsmith_core::time::unix_secs_i64().div_euclid(86_400))
}

/// `YYYY-MM-DD` of a count of days since 1970-01-01 (Hinnant's
/// civil_from_days, as in the log commands).
fn date_of_days(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The file name an outro render gets: `outro-<YYYY-MM-DD>.mp4` (a second
/// one that day becomes `-2` when it is copied into the series).
pub fn render_name(today: &str) -> String {
    format!("outro-{today}.mp4")
}

/// The export name of the outro project in `project_dir`: `<outro id>-outro`
/// (`<series folder>-outro` for one made by the first version), where any
/// other project gets its folder's name, which for an outro is `project`.
/// `None` when it is not an outro project.
pub fn export_name(project_dir: &Path) -> Option<String> {
    if !is_outro_project(project_dir) {
        return None;
    }
    let root = outro_root(project_dir);
    let named = if root == project_dir {
        project_dir.parent()?
    } else {
        root.as_path()
    };
    Some(format!("{}-outro", named.file_name()?.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use vodsmith_core::model::ClipContent;

    use super::*;

    const CSV: &str =
        "Member,Current level,Price\nAmy Example,Member,$4.99\nBo Example,Small,$0.99\n";

    /// An outro's folder with its record, as `OutroList::add` makes it.
    fn outro_dir(library: &Path, id: &str) -> PathBuf {
        let mut list = crate::outros::OutroList::load_from(library).unwrap();
        list.add(crate::outros::Outro {
            id: id.into(),
            name: id.into(),
            ..Default::default()
        })
        .unwrap();
        list.dir_of(id)
    }

    fn small(dir: &Path, csv: Option<&Path>) -> Result<(ProjectPaths, Vec<String>)> {
        create_sized(
            dir,
            csv,
            (640, 360),
            FrameRate::new(60, 1),
            &|_| {},
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn a_new_outro_project_has_the_kdenlive_layers_and_the_roll() {
        let t = tempfile::tempdir().unwrap();
        let dir = outro_dir(t.path(), "members");
        let csv = t.path().join("Your members.csv");
        std::fs::write(&csv, CSV).unwrap();
        let (paths, warnings) = small(&project_of(&dir), Some(&csv)).expect("created");
        assert_eq!(paths.root(), dir.join("project"));
        assert!(is_outro_project(paths.root()));
        assert!(
            warnings.iter().all(|w| w.contains("font")),
            "only a missing font may be reported: {warnings:?}"
        );
        assert!(
            members_dir(paths.root()).join("Your members.csv").is_file(),
            "kept"
        );
        let p = io::load(&paths).unwrap();
        assert_eq!((p.settings.width, p.settings.height), (640, 360));
        assert!(p.settings.explicit, "adding footage keeps the size");
        let names: Vec<&str> = p.tracks.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"V1 Footage"));
        assert!(names.contains(&"O1 Credit roll") && names.contains(&"O2 Thank you"));
        let music = p.tracks.iter().find(|t| t.name == "A1 Music").unwrap();
        assert_eq!(music.gain, MUSIC_GAIN);
        assert!(
            p.tracks
                .iter()
                .find(|t| t.role == Some(AudioRole::Game))
                .unwrap()
                .muted
        );
        let o: Vec<_> = p
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Overlay)
            .collect();
        let on = |id| p.clips.iter().find(|c| c.track == id).unwrap();
        let thanks = on(o[1].id);
        assert!(matches!(
            &thanks.content,
            ClipContent::Image { text: Some(_), .. }
        ));
        assert_eq!(thanks.fade_in, Ns(1_250_000_000));
        let roll_clip = on(o[0].id);
        let ClipContent::Image {
            roll: Some(r),
            image,
            ..
        } = &roll_clip.content
        else {
            panic!("no roll")
        };
        assert_eq!(r.frames, 1800);
        assert!(r.block.lines.iter().any(|l| l.text == "Amy Example"));
        assert!(
            Path::new(image)
                .parent()
                .unwrap()
                .join("01799.png")
                .is_file()
        );
        // A second create refuses to overwrite it.
        assert!(small(&project_of(&dir), None).is_err());
    }

    #[test]
    fn without_an_export_it_says_there_is_no_roll_and_a_bad_one_writes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let dir = project_of(&outro_dir(t.path(), "plain"));
        let (paths, warnings) = small(&dir, None).unwrap();
        assert!(warnings.iter().any(|w| w.contains("no credit roll")));
        let p = io::load(&paths).unwrap();
        assert!(
            !p.clips
                .iter()
                .any(|c| matches!(&c.content, ClipContent::Image { roll: Some(_), .. }))
        );
        // An unreadable export fails before the project is made.
        let other = project_of(&outro_dir(t.path(), "other"));
        let bad = t.path().join("bad.csv");
        std::fs::write(&bad, "Name,Tier\nx,y\n").unwrap();
        assert!(small(&other, Some(&bad)).is_err());
        assert!(!other.exists());
    }

    #[test]
    fn an_outro_exports_under_its_own_name() {
        let t = tempfile::tempdir().unwrap();
        let dir = outro_dir(t.path(), "members");
        let project = project_of(&dir);
        assert_eq!(export_name(&project), None, "no marker yet");
        let marker = ProjectPaths::new(&project).state_dir().join(MARKER);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, "").unwrap();
        assert_eq!(export_name(&project).as_deref(), Some("members-outro"));
        let series = t.path().join("brightvale");
        std::fs::create_dir_all(series.join("outro")).unwrap();
        std::fs::write(crate::series::series_file(&series), "{}").unwrap();
        assert_eq!(
            export_name(&series.join("outro")).as_deref(),
            Some("brightvale-outro")
        );
    }

    #[test]
    fn a_render_becomes_the_current_outro_with_an_optional_copy() {
        let t = tempfile::tempdir().unwrap();
        let dir = outro_dir(t.path(), "eq");
        let project = project_of(&dir);
        std::fs::create_dir_all(&project).unwrap();
        assert_eq!(outro_root(&project), dir);
        assert!(render_path(&project).starts_with(dir.join("renders")));
        let rendered = t.path().join("outro-2026-10-27.mp4");
        std::fs::write(&rendered, b"video").unwrap();
        let masters = t.path().join("Rendered Outros");
        let current = use_as_current(&project, &rendered, Some(&masters)).unwrap();
        assert_eq!(current, dir.join("outro.mp4"));
        assert_eq!(std::fs::read(&current).unwrap(), b"video");
        assert!(masters.join("outro-2026-10-27.mp4").is_file());
        std::fs::write(&rendered, b"newer").unwrap();
        use_as_current(&project, &rendered, None).unwrap();
        assert_eq!(std::fs::read(&current).unwrap(), b"newer");
        // Not a real video: no cover, but the render still counts.
        assert!(!cover_path(&dir).exists());
        assert_eq!(render_name("2026-10-27"), "outro-2026-10-27.mp4");
        assert_eq!(date_of_days(0), "1970-01-01");
        assert_eq!(date_of_days(20_753), "2026-10-27");
    }

    #[test]
    fn members_command_adds_then_updates_and_reports() {
        let t = tempfile::tempdir().unwrap();
        let root = outro_dir(t.path(), "m");
        let dir = project_of(&root);
        let (paths, _) = small(&dir, None).unwrap();
        let mut p = io::load(&paths).unwrap();
        let csv = t.path().join("Your members.csv");
        std::fs::write(
            &csv,
            "Member,Current level,Price\nAmy Example,Member,$4.99\nCy Example,Member,$4.99\nBo Example,Small,$0.99\n",
        )
        .unwrap();
        let keep = keep_dir(&dir, None);
        assert_eq!(keep, Some(members_dir(&dir)));
        let go = |p: &Project| {
            members_command(
                p,
                &paths,
                keep.as_deref(),
                &csv,
                Ns::ZERO,
                &|_| {},
                &AtomicBool::new(false),
            )
            .unwrap()
        };
        let (cmd, report) = go(&p);
        assert!(matches!(
            cmd,
            EditCommand::AddRoll { .. } | EditCommand::Batch { .. }
        ));
        assert_eq!(
            report.tiers,
            [("MEMBER".to_string(), 2), ("SMALL".to_string(), 1)]
        );
        assert_eq!(report.members, 3);
        assert!(report.px_per_s > 0.0 && report.name_secs > 4.0);
        assert!(root.join("members/Your members.csv").is_file(), "kept");
        Executor::execute(&mut p, cmd, Author::User).unwrap();
        assert_eq!(roll_report(&p).unwrap().members, 3);
        let (cmd, _) = go(&p);
        assert!(matches!(cmd, EditCommand::EditRoll { .. }), "{cmd:?}");
    }

    #[test]
    fn a_take_becomes_the_footage_or_the_music_cut_to_the_outro() {
        let Some(fixtures) = crate::testsupport_fixture_dir() else {
            eprintln!("skipping: no fixtures");
            return;
        };
        let t = tempfile::tempdir().unwrap();
        let dir = project_of(&outro_dir(t.path(), "eq"));
        small(&dir, None).unwrap();
        // a.mov is 6 s: shorter than the outro, kept whole at 0.
        use_take(&dir, &fixtures.join("a.mov"), Take::Footage).unwrap();
        let p = io::load(&ProjectPaths::new(&dir)).unwrap();
        let v1 = p
            .tracks
            .iter()
            .find(|t| t.kind == TrackKind::Video)
            .unwrap()
            .id;
        let on = |p: &Project, id| {
            p.clips
                .iter()
                .filter(|c| c.track == id)
                .cloned()
                .collect::<Vec<_>>()
        };
        let f = on(&p, v1);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].timeline_start, Ns::ZERO);
        let audio_tracks: Vec<_> = p
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Audio)
            .map(|t| t.id)
            .collect();
        assert!(
            p.clips.iter().all(|c| !audio_tracks.contains(&c.track)),
            "footage has no sound"
        );
        // Again with another take: the old one goes.
        use_take(&dir, &fixtures.join("b.mov"), Take::Footage).unwrap();
        let p = io::load(&ProjectPaths::new(&dir)).unwrap();
        assert_eq!(on(&p, v1).len(), 1);
        // Music (a file not already in the project): on the music track at 0.
        use_take(&dir, &fixtures.join("hevc.mkv"), Take::Music).unwrap();
        let p = io::load(&ProjectPaths::new(&dir)).unwrap();
        let music = p
            .tracks
            .iter()
            .find(|t| t.role == Some(AudioRole::Music))
            .unwrap();
        let m = on(&p, music.id);
        assert!(!m.is_empty());
        assert!(m.iter().all(|c| c.timeline_start == Ns::ZERO));
        assert_eq!(music.gain, MUSIC_GAIN, "the track keeps -26 dB");
        // Placed outside the editor: no editing copies yet, so the music's
        // audio WAV is reported missing (the editor queues it on open; a
        // render refuses until it exists).
        let paths = ProjectPaths::new(&dir);
        let missing = crate::ingest::missing_media(&p, &paths);
        let song = missing
            .iter()
            .find(|m| m.path.ends_with("hevc.mkv"))
            .expect("the music is missing its WAV");
        assert!(song.audio);
        assert!(!song.streams.is_empty());
        let key = p
            .assets
            .iter()
            .find(|a| a.path.ends_with("hevc.mkv"))
            .unwrap()
            .cache_key
            .clone();
        let pdir = crate::proxy::proxy_dir(&paths, &key);
        std::fs::create_dir_all(&pdir).unwrap();
        for n in &song.streams {
            std::fs::write(pdir.join(format!("audio_{n}.wav")), b"x").unwrap();
        }
        let after = crate::ingest::missing_media(&p, &paths);
        assert!(
            after.iter().find(|m| m.key == key).is_none_or(|m| !m.audio),
            "the WAVs are there now"
        );
    }

    #[test]
    fn the_cover_is_the_middle_frame_of_the_current_render() {
        let Some(fixtures) = crate::testsupport_fixture_dir() else {
            eprintln!("skipping: no fixtures");
            return;
        };
        let t = tempfile::tempdir().unwrap();
        let dir = outro_dir(t.path(), "eq");
        std::fs::copy(fixtures.join("a.mov"), dir.join(crate::outros::CURRENT)).unwrap();
        let cover = make_cover(&dir).unwrap();
        let img = image::open(&cover).unwrap();
        assert_eq!((img.width(), img.height()), (640, 360));
    }
}
