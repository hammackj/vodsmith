//! Shorts: `AddShort`, `EditShort`, `SetCropKeys`,
//! `RemoveShort`, the `ReplaceShorts` primitive, the crop maths, and
//! [`fix_shorts`], which keeps every short valid after any other edit.
//!
//! # Validity (checked by [`validate_shorts`])
//! - the name is not blank, at most 100 characters, has no path separator or
//!   control character and is not `.` or `..` (it becomes a file name);
//! - `0 <= range.start < range.end <= timeline end`;
//! - crop keys are strictly increasing in `at`, each `0 <= at <= range.len()`,
//!   and each `x` is finite and inside [`crop_x_bounds`] of the project's
//!   frame size (so the window stays inside the frame);
//! - captions, when set, have 1 to 3 lines, 8 to 60 characters per line and a
//!   size of 16 to 200 px.
//!
//! The length limit is not part of validity: it is a per-user setting passed
//! with `AddShort`/`EditShort` (default [`DEFAULT_SHORT_LIMIT`], 60 s) and
//! only checked when a range is set. Edits to the timeline can only shorten
//! a short, so they never break it.
//!
//! # Keeping shorts valid
//! [`fix_shorts`] runs once per top-level command after the transition
//! clean-up (see `EditCommand::apply_as`). A short keeps its timeline range.
//! Per short, in order:
//! 1. `range.start >= timeline end` (this includes an empty timeline): the
//!    short is removed;
//! 2. `range.end > timeline end`: `range.end` becomes the timeline end;
//! 3. crop keys with `at > range.len()` are dropped and, when that happens
//!    and the last kept key is before the end, a key is added at
//!    `range.len()` holding the crop the short had there (the look at the new
//!    end does not change);
//! 4. any `x` outside the bounds for the current frame size (also after a
//!    project size change) is clamped.
//!
//! Each change adds a note. The command's inverse is wrapped so that undo
//! puts the shorts back exactly (`ReplaceShorts` of the state right after the
//! command, then the command's own inverse).
//!
//! # Crop maths
//! The output is 9:16 and uses the full frame height `H`. For a frame of
//! `W x H` the window is `w x H` with `w = 2 * round(H * 9 / 32)` (nearest
//! even number, `2560x1440 -> 810x1440`), at most `W`. With `f = w / W`, a
//! key `x` is valid in `[f / 2, 1 - f / 2]`. The crop at short time `t` is
//! linear between the two keys around `t`, constant before the first and
//! after the last key, and `0.5` with no keys. The source rectangle is
//! `left = round(x * W - w / 2)` clamped to `0 ..= W - w`, `top = 0`.

use std::collections::HashSet;

use crate::model::{Author, CaptionStyle, CropKey, DEFAULT_SHORT_LIMIT, Project, Short, ShortId};
use crate::time::{Ns, Range};

use super::{CaptionsEdit, EditCommand, EditError, used_ids};

/// Longest short name, in characters.
pub const MAX_SHORT_NAME_CHARS: usize = 100;
/// Tolerance when checking a stored `x` against its bounds.
const X_EPS: f64 = 1e-9;

/// A source rectangle in pixels of the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Width in pixels of the 9:16 window for a `frame_w x frame_h` frame: the
/// nearest even number to `frame_h * 9 / 16`, at most `frame_w`.
pub fn crop_window_width(frame_w: u32, frame_h: u32) -> u32 {
    if frame_w == 0 || frame_h == 0 {
        return 0;
    }
    let even = (u64::from(frame_h) * 9 + 16) / 32 * 2;
    even.clamp(1, u64::from(frame_w)) as u32
}

/// The allowed range of a key's `x` for a frame size: the window's centre
/// stays at least half a window away from both edges.
pub fn crop_x_bounds(frame_w: u32, frame_h: u32) -> (f64, f64) {
    if frame_w == 0 {
        return (0.5, 0.5);
    }
    let half = f64::from(crop_window_width(frame_w, frame_h)) / f64::from(frame_w) / 2.0;
    (half, 1.0 - half)
}

fn clamp_x(x: f64, bounds: (f64, f64)) -> f64 {
    x.clamp(bounds.0, bounds.1)
}

/// The crop centre (fraction of the frame width) at `t`, relative to the
/// short's start. Not clamped to any frame; `0.5` with no keys.
pub fn crop_at(short: &Short, t: Ns) -> f64 {
    keys_at(&short.crop, t)
}

fn keys_at(keys: &[CropKey], t: Ns) -> f64 {
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else {
        return 0.5;
    };
    if t <= first.at {
        return first.x;
    }
    if t >= last.at {
        return last.x;
    }
    let i = keys.partition_point(|k| k.at <= t);
    let (a, b) = (&keys[i - 1], &keys[i]);
    let frac = (t.0 - a.at.0) as f64 / (b.at.0 - a.at.0) as f64;
    a.x + (b.x - a.x) * frac
}

/// The source rectangle of the window at `t` for a `frame_w x frame_h`
/// frame (the crop clamped to the frame, see the module docs).
pub fn crop_rect(short: &Short, t: Ns, frame_w: u32, frame_h: u32) -> CropRect {
    let w = crop_window_width(frame_w, frame_h);
    let x = clamp_x(crop_at(short, t), crop_x_bounds(frame_w, frame_h));
    let left = (x * f64::from(frame_w) - f64::from(w) / 2.0).round();
    let left = left.clamp(0.0, f64::from(frame_w - w.min(frame_w))) as u32;
    CropRect {
        x: left,
        y: 0,
        w,
        h: frame_h,
    }
}

fn name_of(s: &Short) -> String {
    format!("short {} \"{}\"", s.id, s.name)
}

fn check_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("the short's name must not be empty".to_string());
    }
    let n = name.chars().count();
    if n > MAX_SHORT_NAME_CHARS {
        return Err(format!(
            "the short's name is too long ({n} characters, the limit is {MAX_SHORT_NAME_CHARS})"
        ));
    }
    if name.trim() == "." || name.trim() == ".." {
        return Err("the short's name must not be . or ..".to_string());
    }
    if name
        .chars()
        .any(|c| c == '/' || c == '\\' || c.is_control())
    {
        return Err(
            "the short's name is used as a file name: no slashes or control characters".to_string(),
        );
    }
    Ok(())
}

fn check_captions(c: &CaptionStyle) -> Result<(), String> {
    if !(1..=3).contains(&c.max_lines) {
        return Err("captions need 1 to 3 lines".to_string());
    }
    if !(8..=60).contains(&c.max_chars) {
        return Err("captions need 8 to 60 characters per line".to_string());
    }
    if !(16..=200).contains(&c.size) {
        return Err("caption size must be 16 to 200 pixels".to_string());
    }
    Ok(())
}

fn check_range(p: &Project, r: Range) -> Result<(), String> {
    let end = p.timeline_duration();
    if r.start.0 < 0 {
        return Err(format!(
            "the range starts before the timeline ({})",
            r.start.to_clock_exact()
        ));
    }
    if r.end <= r.start {
        return Err("the range is empty; its end must be after its start".to_string());
    }
    if r.end > end {
        return Err(format!(
            "the range ends at {} but the timeline ends at {}",
            r.end.to_clock(),
            end.to_clock()
        ));
    }
    Ok(())
}

fn check_keys(p: &Project, s: &Short) -> Result<(), String> {
    let len = s.range.len();
    let bounds = crop_x_bounds(p.settings.width, p.settings.height);
    for (i, k) in s.crop.iter().enumerate() {
        if k.at.0 < 0 || k.at > len {
            return Err(format!(
                "crop key at {} is outside the short (0 to {})",
                k.at.to_clock_exact(),
                len.to_clock_exact()
            ));
        }
        if i > 0 && s.crop[i - 1].at >= k.at {
            return Err("crop keys must be in strictly increasing order of time".to_string());
        }
        if !k.x.is_finite() || k.x < bounds.0 - X_EPS || k.x > bounds.1 + X_EPS {
            return Err(format!(
                "crop key x {} is outside {:.4} to {:.4} for this frame",
                k.x, bounds.0, bounds.1
            ));
        }
    }
    Ok(())
}

fn validate_one(p: &Project, s: &Short) -> Result<(), String> {
    check_name(&s.name)?;
    check_range(p, s.range)?;
    check_keys(p, s)?;
    if let Some(c) = &s.captions {
        check_captions(c)?;
    }
    Ok(())
}

/// Checks every short; the first problem as `(id, reason)`. Used by
/// `check_invariants`.
pub fn validate_shorts(p: &Project) -> Result<(), (ShortId, String)> {
    for s in &p.shorts {
        validate_one(p, s).map_err(|why| (s.id, why))?;
    }
    for pair in p.shorts.windows(2) {
        if pair[0].id >= pair[1].id {
            return Err((pair[1].id, "shorts are not sorted by id".to_string()));
        }
    }
    Ok(())
}

/// Drops the keys after `len` and keeps the look at the new end (see the
/// module docs). True if anything changed.
fn fit_keys(keys: &mut Vec<CropKey>, len: Ns) -> bool {
    if keys.last().is_none_or(|k| k.at <= len) {
        return false;
    }
    let at_end = keys_at(keys, len);
    keys.retain(|k| k.at <= len);
    if keys.last().is_none_or(|k| k.at < len) {
        keys.push(CropKey { at: len, x: at_end });
    }
    true
}

fn limit_of(max_len: Option<Ns>) -> Result<Ns, EditError> {
    match max_len {
        None => Ok(DEFAULT_SHORT_LIMIT),
        Some(m) if m.0 > 0 => Ok(m),
        Some(_) => Err(EditError::InvalidArgument(
            "the length limit must be positive",
        )),
    }
}

/// Snaps a requested range to the project's frames (with a note) and checks
/// it against the timeline and the length limit.
fn prepare_range(
    p: &Project,
    range: Range,
    limit: Ns,
    notes: &mut Vec<String>,
) -> Result<Range, EditError> {
    if range.start.0 < 0 {
        return Err(EditError::Invalid(format!(
            "time {} is before the start of the timeline; times must not be negative",
            range.start.to_clock_exact()
        )));
    }
    let fps = p.settings.fps;
    let snapped = Range::new(fps.snap(range.start), fps.snap(range.end));
    if snapped != range {
        notes.push(format!(
            "short range snapped to frames: {} to {}",
            snapped.start.to_clock(),
            snapped.end.to_clock()
        ));
    }
    check_range(p, snapped).map_err(EditError::Invalid)?;
    if snapped.len() > limit {
        return Err(EditError::Invalid(format!(
            "the short is {} long; the limit is {}",
            snapped.len().to_clock(),
            limit.to_clock()
        )));
    }
    Ok(snapped)
}

pub(super) fn add_short(
    p: &mut Project,
    name: String,
    range: Range,
    captions: Option<CaptionStyle>,
    max_len: Option<Ns>,
    author: Author,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let limit = limit_of(max_len)?;
    let name = name.trim().to_string();
    check_name(&name).map_err(EditError::Invalid)?;
    if let Some(c) = &captions {
        check_captions(c).map_err(EditError::Invalid)?;
    }
    let range = prepare_range(p, range, limit, notes)?;
    let id = ShortId(p.alloc_id());
    let short = Short {
        id,
        name,
        range,
        crop: Vec::new(),
        captions,
        hide_titles: false,
        created_by: author,
    };
    p.shorts.push(short);
    Ok(EditCommand::RemoveShort { id })
}

/// The fields an `EditShort` changes (`None` leaves a field alone).
pub(super) struct ShortFields {
    pub name: Option<String>,
    pub range: Option<Range>,
    pub captions: Option<CaptionsEdit>,
    pub hide_titles: Option<bool>,
}

pub(super) fn edit_short(
    p: &mut Project,
    id: ShortId,
    fields: ShortFields,
    max_len: Option<Ns>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let ShortFields {
        name,
        range,
        captions,
        hide_titles,
    } = fields;
    if name.is_none() && range.is_none() && captions.is_none() && hide_titles.is_none() {
        return Err(EditError::NothingToDo);
    }
    let limit = limit_of(max_len)?;
    let index = p
        .shorts
        .iter()
        .position(|s| s.id == id)
        .ok_or(EditError::UnknownShort(id))?;
    let old = p.shorts[index].clone();
    let mut new = old.clone();
    if let Some(n) = name {
        new.name = n.trim().to_string();
        check_name(&new.name).map_err(EditError::Invalid)?;
    }
    if let Some(r) = range {
        new.range = prepare_range(p, r, limit, notes)?;
        if fit_keys(&mut new.crop, new.range.len()) {
            notes.push(format!(
                "{}: crop keys after the new end were dropped",
                name_of(&new)
            ));
        }
    }
    match captions {
        None => {}
        Some(CaptionsEdit::Off) => new.captions = None,
        Some(CaptionsEdit::Set(c)) => {
            check_captions(&c).map_err(EditError::Invalid)?;
            new.captions = Some(c);
        }
    }
    if let Some(h) = hide_titles {
        new.hide_titles = h;
    }
    if new == old {
        return Err(EditError::Nothing(format!(
            "{} is already that",
            name_of(&old)
        )));
    }
    validate_one(p, &new).map_err(EditError::Invalid)?;
    p.shorts[index] = new;
    Ok(EditCommand::ReplaceShorts {
        remove: vec![id],
        insert: vec![old],
    })
}

pub(super) fn set_crop_keys(
    p: &mut Project,
    id: ShortId,
    mut keys: Vec<CropKey>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let index = p
        .shorts
        .iter()
        .position(|s| s.id == id)
        .ok_or(EditError::UnknownShort(id))?;
    let old = p.shorts[index].clone();
    if keys.iter().any(|k| !k.x.is_finite()) {
        return Err(EditError::InvalidArgument("crop x must be a finite number"));
    }
    keys.sort_by_key(|k| k.at);
    let bounds = crop_x_bounds(p.settings.width, p.settings.height);
    let mut clamped = false;
    for k in &mut keys {
        let x = clamp_x(k.x, bounds);
        clamped |= x != k.x;
        k.x = x;
    }
    if clamped {
        notes.push(format!(
            "crop x clamped to {:.4} to {:.4} so the window stays inside the frame",
            bounds.0, bounds.1
        ));
    }
    let mut new = old.clone();
    new.crop = keys;
    if new == old {
        return Err(EditError::Nothing(format!(
            "{} already has those crop keys",
            name_of(&old)
        )));
    }
    check_keys(p, &new).map_err(EditError::Invalid)?;
    p.shorts[index] = new;
    Ok(EditCommand::ReplaceShorts {
        remove: vec![id],
        insert: vec![old],
    })
}

pub(super) fn remove_short(p: &mut Project, id: ShortId) -> Result<EditCommand, EditError> {
    let index = p
        .shorts
        .iter()
        .position(|s| s.id == id)
        .ok_or(EditError::UnknownShort(id))?;
    let old = p.shorts.remove(index);
    Ok(EditCommand::ReplaceShorts {
        remove: Vec::new(),
        insert: vec![old],
    })
}

/// Low-level primitive and the inverse of the others: removes `remove`, then
/// inserts `insert` exactly as given (same rules as `replace_transitions`:
/// missing ids to remove are skipped, validity is not checked).
pub(super) fn replace_shorts(
    p: &mut Project,
    remove: Vec<ShortId>,
    insert: Vec<Short>,
) -> Result<EditCommand, EditError> {
    let gone: HashSet<ShortId> = remove.iter().copied().collect();
    if gone.len() != remove.len() {
        return Err(EditError::InvalidArgument(
            "a short is listed twice for removal",
        ));
    }
    let mut taken = used_ids(p, &HashSet::new());
    for s in p.shorts.iter().filter(|s| gone.contains(&s.id)) {
        taken.remove(&s.id.0);
    }
    for s in &insert {
        if !taken.insert(s.id.0) {
            return Err(EditError::IdInUse(s.id.0));
        }
    }
    let inserted: Vec<ShortId> = insert.iter().map(|s| s.id).collect();
    let mut removed = Vec::new();
    p.shorts.retain(|s| {
        if gone.contains(&s.id) {
            removed.push(s.clone());
            false
        } else {
            true
        }
    });
    removed.sort_by_key(|s| remove.iter().position(|id| *id == s.id));
    for s in insert {
        p.reserve_id(s.id.0);
        p.shorts.push(s);
    }
    Ok(EditCommand::ReplaceShorts {
        remove: inserted,
        insert: removed,
    })
}

/// Keeps every short valid (see the module docs). Returns true if any short
/// changed or was removed; the caller then wraps the inverse.
pub fn fix_shorts(p: &mut Project, notes: &mut Vec<String>) -> bool {
    if p.shorts.is_empty() {
        return false;
    }
    let end = p.timeline_duration();
    let bounds = crop_x_bounds(p.settings.width, p.settings.height);
    let original = std::mem::take(&mut p.shorts);
    let mut done = Vec::with_capacity(original.len());
    for orig in &original {
        let mut s = orig.clone();
        if s.range.start >= end {
            notes.push(format!(
                "{} removed: the timeline now ends at {}, before its start",
                name_of(&s),
                end.to_clock()
            ));
            continue;
        }
        if s.range.end > end {
            notes.push(format!(
                "{} shortened: its end moved from {} to the timeline end {}",
                name_of(&s),
                s.range.end.to_clock(),
                end.to_clock()
            ));
            s.range.end = end;
        }
        if fit_keys(&mut s.crop, s.range.len()) {
            notes.push(format!(
                "{}: crop keys after its new end were dropped",
                name_of(&s)
            ));
        }
        let mut reclamped = false;
        for k in &mut s.crop {
            let x = clamp_x(k.x, bounds);
            reclamped |= x != k.x;
            k.x = x;
        }
        if reclamped {
            notes.push(format!(
                "{}: crop x clamped to keep the window inside the frame",
                name_of(&s)
            ));
        }
        done.push(s);
    }
    let changed = original != done;
    p.shorts = done;
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Executor;
    use crate::model::{Author, ClipId};
    use crate::query::check_invariants;
    use crate::testutil::*;

    /// V1: c10 [0,60) and c11 [60,90) of GAME; 1920x1080 at 30 fps.
    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(60)),
                clip(11, V1, secs(60), secs(30)),
            ],
        );
        p
    }

    const H: ShortId = ShortId(12);

    fn add(a: i64, b: i64) -> EditCommand {
        EditCommand::AddShort {
            name: "Clutch".into(),
            range: Range::new(secs(a), secs(b)),
            captions: None,
            max_len: None,
        }
    }

    fn with_short() -> Project {
        let mut p = base();
        run(&mut p, add(10, 50));
        assert_eq!(p.shorts[0].id, H);
        p
    }

    fn keys(v: &[(i64, f64)]) -> Vec<CropKey> {
        v.iter()
            .map(|(s, x)| CropKey {
                at: secs(*s),
                x: *x,
            })
            .collect()
    }

    fn with_keys() -> Project {
        let mut p = with_short();
        run(
            &mut p,
            EditCommand::SetCropKeys {
                id: H,
                keys: keys(&[(0, 0.3), (20, 0.7), (40, 0.5)]),
            },
        );
        p
    }

    fn run_notes(p: &Project, cmd: EditCommand) -> (Project, Vec<String>) {
        let mut w = p.clone();
        let applied = Executor::execute(&mut w, cmd, Author::User).expect("apply");
        check_invariants(&w).expect("invariants after apply");
        let after = w.clone();
        Executor::execute(&mut w, applied.inverse, Author::User).expect("undo");
        check_invariants(&w).expect("invariants after undo");
        assert!(same_content(&w, p), "undo did not restore the project");
        // Redo replays the recorded command to the same result.
        let mut r = p.clone();
        Executor::execute(&mut r, applied.command, Author::User).expect("redo");
        assert!(same_content(&r, &after), "redo differs");
        (after, applied.notes)
    }

    fn err(p: &Project, cmd: EditCommand) -> String {
        let mut w = p.clone();
        let e = Executor::execute(&mut w, cmd, Author::User).expect_err("should fail");
        assert_eq!(&w, p, "a failed command changed the project");
        e.to_string()
    }

    #[test]
    fn window_width_and_bounds() {
        assert_eq!(crop_window_width(2560, 1440), 810);
        assert_eq!(crop_window_width(1920, 1080), 608);
        assert_eq!(
            crop_window_width(1000, 1920),
            1000,
            "narrow frame: all of it"
        );
        let (lo, hi) = crop_x_bounds(2560, 1440);
        assert_eq!(lo, 405.0 / 2560.0);
        assert_eq!(hi, 1.0 - 405.0 / 2560.0);
        assert_eq!(crop_x_bounds(1000, 1920), (0.5, 0.5));
    }

    #[test]
    fn interpolation() {
        let mut s = with_keys().shorts[0].clone();
        assert_eq!(crop_at(&s, secs(0)), 0.3);
        assert_eq!(crop_at(&s, secs(10)), 0.5);
        assert_eq!(crop_at(&s, secs(20)), 0.7);
        assert_eq!(crop_at(&s, secs(30)), 0.6);
        assert_eq!(crop_at(&s, secs(40)), 0.5);
        assert_eq!(crop_at(&s, secs(99)), 0.5, "held after the last key");
        s.crop.truncate(1);
        assert_eq!(crop_at(&s, secs(25)), 0.3, "one key is static");
        s.crop.clear();
        assert_eq!(crop_at(&s, secs(25)), 0.5, "no keys centres");
    }

    #[test]
    fn source_rectangle() {
        let mut s = with_short().shorts[0].clone();
        let r = crop_rect(&s, secs(0), 2560, 1440);
        assert_eq!(
            r,
            CropRect {
                x: 875,
                y: 0,
                w: 810,
                h: 1440
            }
        );
        s.crop = keys(&[(0, 0.0), (10, 1.0)]);
        assert_eq!(
            crop_rect(&s, secs(0), 2560, 1440).x,
            0,
            "clamped to the left edge"
        );
        assert_eq!(
            crop_rect(&s, secs(10), 2560, 1440).x,
            1750,
            "and to the right"
        );
        // Halfway between the clamped extremes, in the middle.
        assert_eq!(crop_rect(&s, secs(5), 2560, 1440).x, 875);
        let r = crop_rect(&s, secs(0), 1920, 1080);
        assert_eq!((r.x, r.w, r.h), (0, 608, 1080));
    }

    #[test]
    fn add_round_trip_records_author() {
        let p = base();
        let (after, notes) = run_notes(&p, add(10, 50));
        assert!(notes.is_empty());
        let s = &after.shorts[0];
        assert_eq!(s.id, H);
        assert_eq!(s.range, Range::new(secs(10), secs(50)));
        assert!(s.crop.is_empty() && s.captions.is_none());
        assert_eq!(s.created_by, Author::User);
        let mut w = p.clone();
        Executor::execute(&mut w, add(0, 5), Author::Agent).unwrap();
        assert_eq!(w.shorts[0].created_by, Author::Agent);
    }

    #[test]
    fn add_snaps_to_frames_with_a_note() {
        let (after, notes) = run_notes(
            &base(),
            EditCommand::AddShort {
                name: " Odd ".into(),
                range: Range::new(Ns(1_010_000_000), secs(5)),
                captions: None,
                max_len: None,
            },
        );
        assert_eq!(after.shorts[0].name, "Odd");
        assert_eq!(after.shorts[0].range.start, frames(30));
        assert!(notes.iter().any(|n| n.contains("snapped")), "{notes:?}");
    }

    #[test]
    fn add_validation() {
        let p = base();
        let name = |n: &str| EditCommand::AddShort {
            name: n.into(),
            range: Range::new(secs(0), secs(5)),
            captions: None,
            max_len: None,
        };
        for bad in ["", "  ", "a/b", "a\\b", "..", "x\ny"] {
            err(&p, name(bad));
        }
        err(&p, name(&"x".repeat(101)));
        assert!(err(&p, add(80, 100)).contains("timeline ends at 0:01:30"));
        assert!(err(&p, add(5, 5)).contains("empty"));
        assert!(err(&p, add(9, 5)).contains("empty"));
        err(&p, add(-1, 5));
        err(
            &base(),
            EditCommand::AddShort {
                name: "c".into(),
                range: Range::new(secs(0), secs(5)),
                captions: Some(CaptionStyle {
                    max_lines: 0,
                    ..CaptionStyle::default()
                }),
                max_len: None,
            },
        );
        err(
            &base(),
            EditCommand::AddShort {
                name: "c".into(),
                range: Range::new(secs(0), secs(5)),
                captions: None,
                max_len: Some(Ns(0)),
            },
        );
    }

    #[test]
    fn length_limit() {
        let p = base();
        let m = err(&p, add(0, 61));
        assert!(
            m.contains("0:01:01") && m.contains("limit is 0:01:00"),
            "{m}"
        );
        run_notes(&p, add(0, 60));
        // A configured limit applies instead of the default.
        let long = |max| EditCommand::AddShort {
            name: "Long".into(),
            range: Range::new(secs(0), secs(90)),
            captions: None,
            max_len: max,
        };
        err(&p, long(None));
        run_notes(&p, long(Some(secs(180))));
        let m = err(&p, long(Some(secs(75))));
        assert!(m.contains("limit is 0:01:15"), "{m}");
    }

    #[test]
    fn edit_round_trip_each_field() {
        let p = with_keys();
        let (after, _) = run_notes(
            &p,
            EditCommand::EditShort {
                id: H,
                name: Some("Renamed".into()),
                range: None,
                captions: Some(CaptionsEdit::Set(CaptionStyle::default())),
                max_len: None,
                hide_titles: None,
            },
        );
        assert_eq!(after.shorts[0].name, "Renamed");
        assert_eq!(after.shorts[0].captions, Some(CaptionStyle::default()));
        assert_eq!(after.shorts[0].crop, p.shorts[0].crop);
        let (off, _) = run_notes(
            &after,
            EditCommand::EditShort {
                id: H,
                name: None,
                range: None,
                captions: Some(CaptionsEdit::Off),
                max_len: None,
                hide_titles: None,
            },
        );
        assert!(off.shorts[0].captions.is_none());
    }

    #[test]
    fn edit_caption_style_words_round_trip() {
        let mut p = with_short();
        p.shorts[0].captions = Some(CaptionStyle::default());
        let words = CaptionStyle {
            style: crate::model::CaptionLayout::Words,
            ..CaptionStyle::default()
        };
        let cmd = |c| EditCommand::EditShort {
            id: H,
            name: None,
            range: None,
            captions: Some(CaptionsEdit::Set(c)),
            max_len: None,
            hide_titles: None,
        };
        // `run_notes` also applies the undo and checks it restores `p`.
        let (after, _) = run_notes(&p, cmd(words));
        assert_eq!(after.shorts[0].captions, Some(words));
        assert!(err(&after, cmd(words)).contains("already"));
        let (back, _) = run_notes(&after, cmd(CaptionStyle::default()));
        assert_eq!(back.shorts[0].captions, Some(CaptionStyle::default()));
        // Older files have no `style`: they read as lines.
        let mut v = serde_json::to_value(CaptionStyle::default()).unwrap();
        assert_eq!(v["style"], "lines");
        v.as_object_mut().unwrap().remove("style");
        let old: CaptionStyle = serde_json::from_value(v).unwrap();
        assert_eq!(old.style, crate::model::CaptionLayout::Lines);
        assert_eq!(
            serde_json::to_value(words).unwrap()["style"],
            serde_json::json!("words")
        );
    }

    #[test]
    fn edit_hide_titles_round_trip() {
        let p = with_short();
        assert!(!p.shorts[0].hide_titles);
        let cmd = |h| EditCommand::EditShort {
            id: H,
            name: None,
            range: None,
            captions: None,
            max_len: None,
            hide_titles: Some(h),
        };
        let (after, _) = run_notes(&p, cmd(true));
        assert!(after.shorts[0].hide_titles);
        assert!(err(&p, cmd(false)).contains("already"));
        let (back, _) = run_notes(&after, cmd(false));
        assert!(!back.shorts[0].hide_titles);
        // Old files without the field read as false.
        let mut v = serde_json::to_value(&p.shorts[0]).unwrap();
        v.as_object_mut().unwrap().remove("hide_titles");
        let s: Short = serde_json::from_value(v).unwrap();
        assert!(!s.hide_titles);
    }

    #[test]
    fn edit_range_drops_keys_after_the_new_end_and_keeps_the_look() {
        let p = with_keys(); // range 10..50 (40 s), keys 0, 20, 40
        let (after, notes) = run_notes(
            &p,
            EditCommand::EditShort {
                id: H,
                name: None,
                range: Some(Range::new(secs(10), secs(40))),
                captions: None,
                max_len: None,
                hide_titles: None,
            },
        );
        // 30 s long: the key at 40 s is replaced by one at 30 s holding the
        // value the short had there (0.6).
        assert_eq!(
            after.shorts[0].crop,
            keys(&[(0, 0.3), (20, 0.7), (30, 0.6)])
        );
        assert!(notes.iter().any(|n| n.contains("crop keys")), "{notes:?}");
    }

    #[test]
    fn edit_errors() {
        let p = with_short();
        assert_eq!(
            err(
                &p,
                EditCommand::EditShort {
                    id: H,
                    name: None,
                    range: None,
                    captions: None,
                    max_len: None,
                    hide_titles: None,
                }
            ),
            "nothing to do"
        );
        err(
            &p,
            EditCommand::EditShort {
                id: ShortId(99),
                name: Some("a".into()),
                range: None,
                captions: None,
                max_len: None,
                hide_titles: None,
            },
        );
        err(
            &p,
            EditCommand::EditShort {
                id: H,
                name: Some("Clutch".into()),
                range: None,
                captions: None,
                max_len: None,
                hide_titles: None,
            },
        );
        err(
            &p,
            EditCommand::EditShort {
                id: H,
                name: Some("a/b".into()),
                range: None,
                captions: None,
                max_len: None,
                hide_titles: None,
            },
        );
        let m = err(
            &p,
            EditCommand::EditShort {
                id: H,
                name: None,
                range: Some(Range::new(secs(0), secs(70))),
                captions: None,
                max_len: None,
                hide_titles: None,
            },
        );
        assert!(m.contains("limit"), "{m}");
        err(
            &p,
            EditCommand::EditShort {
                id: H,
                name: None,
                range: Some(Range::new(secs(0), secs(95))),
                captions: None,
                max_len: Some(secs(100)),
                hide_titles: None,
            },
        );
    }

    #[test]
    fn set_keys_sorts_clamps_and_validates() {
        let p = with_short();
        let (after, notes) = run_notes(
            &p,
            EditCommand::SetCropKeys {
                id: H,
                keys: keys(&[(20, 2.0), (0, -1.0), (40, 0.5)]),
            },
        );
        let (lo, hi) = crop_x_bounds(1920, 1080);
        let c = &after.shorts[0].crop;
        assert_eq!(
            c.iter().map(|k| (k.at, k.x)).collect::<Vec<_>>(),
            vec![(secs(0), lo), (secs(20), hi), (secs(40), 0.5)]
        );
        assert!(notes.iter().any(|n| n.contains("clamped")), "{notes:?}");
        err(
            &p,
            EditCommand::SetCropKeys {
                id: H,
                keys: keys(&[(0, 0.5), (0, 0.4)]),
            },
        );
        err(
            &p,
            EditCommand::SetCropKeys {
                id: H,
                keys: keys(&[(41, 0.5)]),
            },
        );
        err(
            &p,
            EditCommand::SetCropKeys {
                id: H,
                keys: keys(&[(-1, 0.5)]),
            },
        );
        err(
            &p,
            EditCommand::SetCropKeys {
                id: H,
                keys: keys(&[(1, f64::NAN)]),
            },
        );
        err(
            &p,
            EditCommand::SetCropKeys {
                id: ShortId(99),
                keys: vec![],
            },
        );
        err(
            &p,
            EditCommand::SetCropKeys {
                id: H,
                keys: vec![],
            },
        ); // already none
        // The key at exactly the end is allowed; clearing works.
        let w = run_notes(
            &p,
            EditCommand::SetCropKeys {
                id: H,
                keys: keys(&[(40, 0.5)]),
            },
        )
        .0;
        run_notes(
            &w,
            EditCommand::SetCropKeys {
                id: H,
                keys: vec![],
            },
        );
    }

    #[test]
    fn remove_round_trip() {
        let p = with_keys();
        let (after, _) = run_notes(&p, EditCommand::RemoveShort { id: H });
        assert!(after.shorts.is_empty());
        err(&after, EditCommand::RemoveShort { id: H });
    }

    #[test]
    fn replace_shorts_is_exact() {
        let p = with_keys();
        let mut moved = p.shorts[0].clone();
        moved.name = "Other".into();
        let (after, _) = run_notes(
            &p,
            EditCommand::ReplaceShorts {
                remove: vec![H],
                insert: vec![moved.clone()],
            },
        );
        assert_eq!(after.shorts[0], moved);
        err(
            &p,
            EditCommand::ReplaceShorts {
                remove: vec![H, H],
                insert: vec![],
            },
        );
        err(
            &p,
            EditCommand::ReplaceShorts {
                remove: vec![],
                insert: vec![p.shorts[0].clone()],
            },
        );
        err(
            &p,
            EditCommand::ReplaceShorts {
                remove: vec![],
                insert: vec![Short {
                    id: ShortId(10),
                    ..p.shorts[0].clone()
                }],
            },
        );
    }

    #[test]
    fn shortening_the_timeline_clamps_the_short_and_undo_restores_it() {
        let p = with_keys(); // range 10..50, timeline 90 s
        // Delete 40..90: the timeline ends at 40, inside the short.
        let (after, notes) = run_notes(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(40), secs(90)),
            },
        );
        let s = &after.shorts[0];
        assert_eq!(s.range, Range::new(secs(10), secs(40)));
        // The key at 40 s (short time) is past the new 30 s length.
        assert_eq!(s.crop, keys(&[(0, 0.3), (20, 0.7), (30, 0.6)]));
        assert!(
            notes
                .iter()
                .any(|n| n.contains("short") && n.contains("shortened")),
            "{notes:?}"
        );
    }

    #[test]
    fn a_short_with_nothing_left_is_removed_and_undo_restores_it() {
        let p = with_keys();
        let (after, notes) = run_notes(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(10), secs(90)),
            },
        );
        assert!(after.shorts.is_empty());
        assert!(notes.iter().any(|n| n.contains("removed")), "{notes:?}");
        // An empty timeline removes everything.
        let (after, _) = run_notes(
            &p,
            EditCommand::RemoveClips {
                ids: vec![ClipId(10), ClipId(11)],
            },
        );
        assert!(after.shorts.is_empty());
    }

    #[test]
    fn edits_that_keep_the_end_leave_shorts_alone() {
        let p = with_keys();
        let (after, notes) = run_notes(
            &p,
            EditCommand::Split {
                at: secs(30),
                clips: None,
            },
        );
        assert_eq!(after.shorts, p.shorts);
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn a_new_frame_size_reclamps_the_keys() {
        let p = with_keys();
        // A portrait project: the window is the whole frame, so x is 0.5.
        let (after, notes) = run_notes(
            &p,
            EditCommand::SetProjectSettings {
                fps: None,
                width: Some(1080),
                height: Some(1920),
                explicit: Some(true),
                proxy_codec: None,
            },
        );
        assert!(after.shorts[0].crop.iter().all(|k| k.x == 0.5));
        assert!(
            notes.iter().any(|n| n.contains("crop x clamped")),
            "{notes:?}"
        );
    }

    #[test]
    fn fixes_and_commands_work_inside_a_batch() {
        let p = base();
        let cmd = EditCommand::Batch {
            commands: vec![
                add(10, 50),
                EditCommand::SetCropKeys {
                    id: H,
                    keys: keys(&[(0, 0.3), (40, 0.7)]),
                },
                EditCommand::EditShort {
                    id: H,
                    name: Some("B".into()),
                    range: None,
                    captions: Some(CaptionsEdit::Set(CaptionStyle::default())),
                    max_len: None,
                    hide_titles: None,
                },
                // Shortens the timeline below the short's end: fixed once,
                // after the whole batch.
                EditCommand::RippleDelete {
                    range: Range::new(secs(30), secs(90)),
                },
            ],
        };
        let (after, _) = run_notes(&p, cmd);
        let s = &after.shorts[0];
        assert_eq!(s.range, Range::new(secs(10), secs(30)));
        assert_eq!(s.name, "B");
        // A batch that removes its own short, then undoes.
        let p = with_keys();
        let (after, _) = run_notes(
            &p,
            EditCommand::Batch {
                commands: vec![
                    EditCommand::RemoveShort { id: H },
                    EditCommand::RippleDelete {
                        range: Range::new(secs(0), secs(20)),
                    },
                ],
            },
        );
        assert!(after.shorts.is_empty());
    }

    #[test]
    fn invariants_catch_a_broken_short() {
        let good = with_keys();
        let break_it = |f: &dyn Fn(&mut Short)| {
            let mut p = good.clone();
            f(&mut p.shorts[0]);
            check_invariants(&p).expect_err("should be invalid")
        };
        break_it(&|s| s.range.end = secs(95));
        break_it(&|s| s.range.start = secs(60));
        break_it(&|s| s.range.start = Ns(-1));
        break_it(&|s| s.name = String::new());
        break_it(&|s| s.crop[1].x = 0.99);
        break_it(&|s| s.crop[1].x = f64::NAN);
        break_it(&|s| s.crop[2].at = secs(41));
        break_it(&|s| s.crop[1].at = secs(0));
        break_it(&|s| {
            s.captions = Some(CaptionStyle {
                size: 5,
                ..CaptionStyle::default()
            })
        });
        let mut p = good.clone();
        p.shorts[0].id = ShortId(1);
        assert!(check_invariants(&p).is_err(), "id collides with a track");
        check_invariants(&good).unwrap();
    }

    #[test]
    fn json_round_trip_of_the_commands() {
        let c = EditCommand::EditShort {
            id: H,
            name: None,
            range: Some(Range::new(secs(1), secs(2))),
            captions: Some(CaptionsEdit::Off),
            max_len: None,
            hide_titles: None,
        };
        let j = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<EditCommand>(&j).unwrap(), c);
        let minimal = r#"{"op":"edit_short","id":12,"name":"x"}"#;
        assert!(serde_json::from_str::<EditCommand>(minimal).is_ok());
    }
}
