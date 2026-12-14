//! What changed between two project states.
//!
//! [`diff`] compares by id (hash lookups, so O(n)) and lists what was added,
//! removed or changed in each collection, with the names of the fields that
//! changed. The API returns [`ProjectDiff::summary`] as the "short diff of
//! what changed" and the engine uses the structured form to sync its timeline
//! incrementally.
//!
//! Not part of the diff: `revision` and `next_id` (bookkeeping that differs
//! on every command). Every list is sorted by id (tracks: by id as well; a
//! pure reorder is reported in `tracks_reordered`).

use std::collections::HashMap;
use std::fmt::Write as _;

use serde::Serialize;

use crate::model::{
    Asset, Clip, Effect, LogAttachment, Marker, Project, Short, SuggestedCut, Track, Transition,
    format_gain,
};
use crate::time::Ns;

/// One item that exists on both sides but differs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Changed<T> {
    pub before: T,
    pub after: T,
    /// The names of the fields that differ, in declaration order.
    pub fields: Vec<&'static str>,
}

/// Added, removed and changed items of one kind.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Changes<T> {
    pub added: Vec<T>,
    pub removed: Vec<T>,
    pub changed: Vec<Changed<T>>,
}

impl<T> Default for Changes<T> {
    fn default() -> Self {
        Changes {
            added: Vec::new(),
            removed: Vec::new(),
            changed: Vec::new(),
        }
    }
}

impl<T> Changes<T> {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProjectDiff {
    pub clips: Changes<Clip>,
    pub tracks: Changes<Track>,
    /// The tracks that exist on both sides are in a different order.
    pub tracks_reordered: bool,
    pub markers: Changes<Marker>,
    pub suggested_cuts: Changes<SuggestedCut>,
    pub assets: Changes<Asset>,
    pub logs: Changes<LogAttachment>,
    pub transitions: Changes<Transition>,
    pub shorts: Changes<Short>,
    pub effects: Changes<Effect>,
    pub settings_changed: bool,
    pub metadata_changed: bool,
    pub duration_before: Ns,
    pub duration_after: Ns,
}

impl ProjectDiff {
    /// True if nothing but bookkeeping differs.
    pub fn is_empty(&self) -> bool {
        self.clips.is_empty()
            && self.tracks.is_empty()
            && !self.tracks_reordered
            && self.markers.is_empty()
            && self.suggested_cuts.is_empty()
            && self.assets.is_empty()
            && self.logs.is_empty()
            && self.transitions.is_empty()
            && self.shorts.is_empty()
            && self.effects.is_empty()
            && !self.settings_changed
            && !self.metadata_changed
            && self.duration_before == self.duration_after
    }

    /// One line per change, e.g. `+ clip c12 on t1 at 0:00:05.000 for 0:00:03.000`,
    /// `~ clip c10: duration, timeline_start`, `- marker m7 "Boss"`, and a final
    /// `duration A -> B` line if the timeline length changed. Empty if
    /// [`is_empty`](Self::is_empty).
    pub fn summary(&self) -> String {
        let mut out = String::new();
        let mut line = |s: String| {
            out.push_str(&s);
            out.push('\n');
        };
        for a in &self.assets.added {
            line(format!("+ asset {}", a.id));
        }
        for a in &self.assets.removed {
            line(format!("- asset {}", a.id));
        }
        for c in &self.assets.changed {
            line(format!("~ asset {}: {}", c.after.id, c.fields.join(", ")));
        }
        for l in &self.logs.added {
            line(format!("+ log {}", l.id));
        }
        for l in &self.logs.removed {
            line(format!("- log {}", l.id));
        }
        for c in &self.logs.changed {
            line(format!("~ log {}: {}", c.after.id, c.fields.join(", ")));
        }
        for t in &self.transitions.added {
            line(format!(
                "+ transition {} {} on {} between {} and {} for {}",
                t.id,
                t.kind.name(),
                t.track,
                t.left,
                t.right,
                t.duration.to_clock()
            ));
        }
        for t in &self.transitions.removed {
            line(format!("- transition {}", t.id));
        }
        for c in &self.transitions.changed {
            line(format!(
                "~ transition {}: {}",
                c.after.id,
                c.fields.join(", ")
            ));
        }
        for s in &self.shorts.added {
            line(format!(
                "+ short {} \"{}\" {} to {}",
                s.id,
                s.name,
                s.range.start.to_clock(),
                s.range.end.to_clock()
            ));
        }
        for s in &self.shorts.removed {
            line(format!("- short {}", s.id));
        }
        for c in &self.shorts.changed {
            line(format!("~ short {}: {}", c.after.id, c.fields.join(", ")));
        }
        for e in &self.effects.added {
            line(format!(
                "+ effect {} {} on {}",
                e.id,
                e.kind().name(),
                e.owner
            ));
        }
        for e in &self.effects.removed {
            line(format!("- effect {}", e.id));
        }
        for c in &self.effects.changed {
            line(format!("~ effect {}: {}", c.after.id, c.fields.join(", ")));
        }
        if self.settings_changed {
            line("~ project settings".to_string());
        }
        if self.metadata_changed {
            line("~ project metadata".to_string());
        }
        for t in &self.tracks.added {
            line(format!("+ track {} \"{}\"", t.id, t.name));
        }
        for t in &self.tracks.removed {
            line(format!("- track {} \"{}\"", t.id, t.name));
        }
        for c in &self.tracks.changed {
            line(format!(
                "~ track {}: {}",
                c.after.id,
                track_changes(&c.before, &c.after, &c.fields)
            ));
        }
        if self.tracks_reordered {
            line("~ tracks reordered".to_string());
        }
        for c in &self.clips.added {
            line(format!(
                "+ clip {} on {} at {} for {}",
                c.id,
                c.track,
                c.timeline_start.to_clock(),
                c.duration.to_clock()
            ));
        }
        for c in &self.clips.removed {
            line(format!(
                "- clip {} (was on {} at {})",
                c.id,
                c.track,
                c.timeline_start.to_clock()
            ));
        }
        for c in &self.clips.changed {
            line(format!(
                "~ clip {}: {}",
                c.after.id,
                clip_changes(&c.before, &c.after, &c.fields)
            ));
        }
        for m in &self.markers.added {
            line(format!(
                "+ marker {} \"{}\" at {}",
                m.id,
                m.name,
                m.at.to_clock()
            ));
        }
        for m in &self.markers.removed {
            line(format!("- marker {} \"{}\"", m.id, m.name));
        }
        for c in &self.markers.changed {
            line(format!(
                "~ marker {}: {}",
                c.after.id,
                marker_changes(&c.before, &c.after, &c.fields)
            ));
        }
        for s in &self.suggested_cuts.added {
            line(format!("+ cut {} ({})", s.id, s.reason));
        }
        for s in &self.suggested_cuts.removed {
            line(format!("- cut {}", s.id));
        }
        for c in &self.suggested_cuts.changed {
            line(format!("~ cut {}: {}", c.after.id, c.fields.join(", ")));
        }
        if self.duration_before != self.duration_after {
            let mut s = String::new();
            let _ = write!(
                s,
                "duration {} -> {}",
                self.duration_before.to_clock(),
                self.duration_after.to_clock()
            );
            line(s);
        }
        out
    }
}

/// Compares `before` and `after`.
pub fn diff(before: &Project, after: &Project) -> ProjectDiff {
    let reordered = {
        let in_after: HashMap<_, _> = after.tracks.iter().map(|t| (t.id, ())).collect();
        let in_before: HashMap<_, _> = before.tracks.iter().map(|t| (t.id, ())).collect();
        let a: Vec<_> = before
            .tracks
            .iter()
            .filter(|t| in_after.contains_key(&t.id))
            .map(|t| t.id)
            .collect();
        let b: Vec<_> = after
            .tracks
            .iter()
            .filter(|t| in_before.contains_key(&t.id))
            .map(|t| t.id)
            .collect();
        a != b
    };
    ProjectDiff {
        clips: changes(&before.clips, &after.clips, |c| c.id, clip_fields),
        tracks: changes(&before.tracks, &after.tracks, |t| t.id, track_fields),
        tracks_reordered: reordered,
        markers: changes(&before.markers, &after.markers, |m| m.id, marker_fields),
        suggested_cuts: changes(
            &before.suggested_cuts,
            &after.suggested_cuts,
            |s| s.id,
            cut_fields,
        ),
        assets: changes(&before.assets, &after.assets, |a| a.id, asset_fields),
        logs: changes(&before.logs, &after.logs, |l| l.id, log_fields),
        transitions: changes(
            &before.transitions,
            &after.transitions,
            |t| t.id,
            transition_fields,
        ),
        shorts: changes(&before.shorts, &after.shorts, |s| s.id, short_fields),
        effects: changes(&before.effects, &after.effects, |e| e.id, effect_fields),
        settings_changed: before.settings != after.settings,
        metadata_changed: before.metadata != after.metadata,
        duration_before: before.timeline_duration(),
        duration_after: after.timeline_duration(),
    }
}

fn changes<T: Clone + PartialEq, I: Ord + Copy + std::hash::Hash>(
    before: &[T],
    after: &[T],
    id: impl Fn(&T) -> I,
    fields: impl Fn(&T, &T) -> Vec<&'static str>,
) -> Changes<T> {
    let old: HashMap<I, &T> = before.iter().map(|t| (id(t), t)).collect();
    let new: HashMap<I, &T> = after.iter().map(|t| (id(t), t)).collect();
    let mut out = Changes::default();
    for t in after {
        match old.get(&id(t)) {
            None => out.added.push(t.clone()),
            Some(o) if *o != t => out.changed.push(Changed {
                fields: fields(o, t),
                before: (*o).clone(),
                after: t.clone(),
            }),
            Some(_) => {}
        }
    }
    out.removed = before
        .iter()
        .filter(|t| !new.contains_key(&id(t)))
        .cloned()
        .collect();
    out.added.sort_by_key(|t| id(t));
    out.removed.sort_by_key(|t| id(t));
    out.changed.sort_by_key(|c| id(&c.after));
    out
}

/// The names whose flag is set.
fn pick(checks: &[(&'static str, bool)]) -> Vec<&'static str> {
    checks
        .iter()
        .filter(|(_, differs)| *differs)
        .map(|(n, _)| *n)
        .collect()
}

fn clip_fields(a: &Clip, b: &Clip) -> Vec<&'static str> {
    pick(&[
        ("track", a.track != b.track),
        ("asset", a.asset != b.asset),
        ("stream_index", a.stream_index != b.stream_index),
        ("source_in", a.source_in != b.source_in),
        ("duration", a.duration != b.duration),
        ("timeline_start", a.timeline_start != b.timeline_start),
        ("gain", a.gain != b.gain),
        ("fade_in", a.fade_in != b.fade_in),
        ("fade_out", a.fade_out != b.fade_out),
        ("link_group", a.link_group != b.link_group),
        ("label", a.label != b.label),
        ("content", a.content != b.content),
        (
            "speed",
            (a.speed, a.speed_audio) != (b.speed, b.speed_audio),
        ),
    ])
}

/// "muted: false -> true, gain: 1.00 -> 0.50": the changed fields of a track
/// with their before and after values.
fn track_changes(a: &Track, b: &Track, fields: &[&'static str]) -> String {
    fields
        .iter()
        .map(|f| match *f {
            "kind" => format!("kind: {:?} \u{2192} {:?}", a.kind, b.kind),
            "name" => format!("name: \"{}\" \u{2192} \"{}\"", a.name, b.name),
            "role" => format!("role: {:?} \u{2192} {:?}", a.role, b.role),
            "muted" => format!("muted: {} \u{2192} {}", a.muted, b.muted),
            "solo" => format!("solo: {} \u{2192} {}", a.solo, b.solo),
            "gain" => format!(
                "gain: {} \u{2192} {}",
                format_gain(a.gain),
                format_gain(b.gain)
            ),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// "gain: 0.00 dB -> -6.02 dB, fade_in: ...": the changed fields of a clip
/// with their before and after values.
fn clip_changes(a: &Clip, b: &Clip, fields: &[&'static str]) -> String {
    const ARROW: &str = "\u{2192}";
    let opt = |l: &Option<String>| {
        l.as_ref()
            .map_or("none".to_string(), |s| format!("\"{s}\""))
    };
    fields
        .iter()
        .map(|f| match *f {
            "track" => format!("track: {} {ARROW} {}", a.track, b.track),
            "asset" => format!("asset: {} {ARROW} {}", a.asset, b.asset),
            "stream_index" => format!(
                "stream_index: {} {ARROW} {}",
                a.stream_index.map_or("none".to_string(), |i| i.to_string()),
                b.stream_index.map_or("none".to_string(), |i| i.to_string())
            ),
            "source_in" => format!(
                "source_in: {} {ARROW} {}",
                a.source_in.to_clock(),
                b.source_in.to_clock()
            ),
            "duration" => format!(
                "duration: {} {ARROW} {}",
                a.duration.to_clock(),
                b.duration.to_clock()
            ),
            "timeline_start" => format!(
                "timeline_start: {} {ARROW} {}",
                a.timeline_start.to_clock(),
                b.timeline_start.to_clock()
            ),
            "gain" => format!(
                "gain: {} {ARROW} {}",
                format_gain(a.gain),
                format_gain(b.gain)
            ),
            "fade_in" => format!(
                "fade_in: {} {ARROW} {}",
                a.fade_in.to_clock(),
                b.fade_in.to_clock()
            ),
            "fade_out" => format!(
                "fade_out: {} {ARROW} {}",
                a.fade_out.to_clock(),
                b.fade_out.to_clock()
            ),
            "link_group" => format!(
                "link: {} {ARROW} {}",
                a.link_group.map_or("none".to_string(), |l| l.to_string()),
                b.link_group.map_or("none".to_string(), |l| l.to_string())
            ),
            "label" => format!("label: {} {ARROW} {}", opt(&a.label), opt(&b.label)),
            "speed" => format!("speed: {} {ARROW} {}", a.speed.label(), b.speed.label()),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The changed fields of a marker with their before and after values.
fn marker_changes(a: &Marker, b: &Marker, fields: &[&'static str]) -> String {
    const ARROW: &str = "\u{2192}";
    fields
        .iter()
        .map(|f| match *f {
            "at" => format!("at: {} {ARROW} {}", a.at.to_clock(), b.at.to_clock()),
            "name" => format!("name: \"{}\" {ARROW} \"{}\"", a.name, b.name),
            "kind" => format!("kind: {:?} {ARROW} {:?}", a.kind, b.kind),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn track_fields(a: &Track, b: &Track) -> Vec<&'static str> {
    pick(&[
        ("kind", a.kind != b.kind),
        ("name", a.name != b.name),
        ("role", a.role != b.role),
        ("muted", a.muted != b.muted),
        ("solo", a.solo != b.solo),
        ("gain", a.gain != b.gain),
    ])
}

fn marker_fields(a: &Marker, b: &Marker) -> Vec<&'static str> {
    pick(&[
        ("at", a.at != b.at),
        ("name", a.name != b.name),
        ("kind", a.kind != b.kind),
    ])
}

fn cut_fields(a: &SuggestedCut, b: &SuggestedCut) -> Vec<&'static str> {
    pick(&[
        ("source", a.source != b.source),
        ("reason", a.reason != b.reason),
        ("confidence", a.confidence != b.confidence),
        ("author", a.author != b.author),
        ("status", a.status != b.status),
    ])
}

fn log_fields(a: &LogAttachment, b: &LogAttachment) -> Vec<&'static str> {
    pick(&[
        ("path", a.path != b.path),
        ("parser_id", a.parser_id != b.parser_id),
        ("character", a.character != b.character),
        ("offset_ns", a.offset_ns != b.offset_ns),
        ("applies_to", a.applies_to != b.applies_to),
    ])
}

fn transition_fields(a: &Transition, b: &Transition) -> Vec<&'static str> {
    pick(&[
        ("track", a.track != b.track),
        ("left", a.left != b.left),
        ("right", a.right != b.right),
        ("kind", a.kind != b.kind),
        ("duration", a.duration != b.duration),
    ])
}

fn short_fields(a: &Short, b: &Short) -> Vec<&'static str> {
    pick(&[
        ("name", a.name != b.name),
        ("range", a.range != b.range),
        ("crop", a.crop != b.crop),
        ("captions", a.captions != b.captions),
        ("hide_titles", a.hide_titles != b.hide_titles),
        ("created_by", a.created_by != b.created_by),
    ])
}

fn effect_fields(a: &Effect, b: &Effect) -> Vec<&'static str> {
    pick(&[
        ("owner", a.owner != b.owner),
        ("enabled", a.enabled != b.enabled),
        ("params", a.params != b.params),
        ("keys", a.keys != b.keys),
    ])
}

fn asset_fields(a: &Asset, b: &Asset) -> Vec<&'static str> {
    pick(&[
        ("path", a.path != b.path),
        ("cache_key", a.cache_key != b.cache_key),
        ("duration", a.duration != b.duration),
        ("video", a.video != b.video),
        ("audio", a.audio != b.audio),
        ("recorded_at", a.recorded_at != b.recorded_at),
        ("content_key", a.content_key != b.content_key),
        ("size", a.size != b.size),
        ("recorded_start", a.recorded_start != b.recorded_start),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::EditCommand;
    use crate::model::{
        AssetId, Author, ClipId, CutStatus, MarkerKind, NewSuggestedCut, SourceRange, TrackKind,
    };
    use crate::testutil::*;
    use crate::time::Range;

    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(10)),
                clip(11, A1, secs(0), secs(10)),
            ],
        );
        p
    }

    /// Runs `cmd` on a copy and diffs.
    fn after(p: &Project, cmd: EditCommand) -> ProjectDiff {
        let mut q = p.clone();
        run(&mut q, cmd);
        diff(p, &q)
    }

    #[test]
    fn shorts_are_diffed() {
        let before = base();
        let mut after = before.clone();
        run(
            &mut after,
            EditCommand::AddShort {
                name: "Clutch".into(),
                range: Range::new(secs(1), secs(5)),
                captions: None,
                max_len: None,
            },
        );
        let id = after.shorts[0].id;
        let d = diff(&before, &after);
        assert_eq!(d.shorts.added.len(), 1);
        assert!(!d.is_empty());
        assert!(d.summary().contains(&format!("+ short {id} \"Clutch\"")));
        let mut renamed = after.clone();
        run(
            &mut renamed,
            EditCommand::EditShort {
                id,
                name: Some("Other".into()),
                range: None,
                captions: None,
                max_len: None,
                hide_titles: None,
            },
        );
        let d = diff(&after, &renamed);
        assert_eq!(d.shorts.changed[0].fields, vec!["name"]);
        assert!(d.summary().contains(&format!("~ short {id}: name")));
        let d = diff(&renamed, &before);
        assert!(d.summary().contains(&format!("- short {id}")));
        assert!(diff(&before, &before).is_empty());
    }

    #[test]
    fn identical_projects_have_an_empty_diff() {
        let p = base();
        let d = diff(&p, &p.clone());
        assert!(d.is_empty());
        assert_eq!(d.summary(), "");
        // Bookkeeping alone is not a change.
        let mut q = p.clone();
        q.revision += 5;
        q.next_id += 5;
        assert!(diff(&p, &q).is_empty());
    }

    #[test]
    fn clip_added_removed_changed() {
        let p = base();
        let d = after(
            &p,
            EditCommand::InsertClips {
                clips: vec![clip(12, V1, secs(10), secs(5))],
            },
        );
        assert_eq!(d.clips.added.len(), 1);
        assert_eq!((d.duration_before, d.duration_after), (secs(10), secs(15)));
        assert_eq!(
            d.summary(),
            "+ clip c12 on t1 at 0:00:10.000 for 0:00:05.000\nduration 0:00:10.000 -> 0:00:15.000\n"
        );

        let d = after(
            &p,
            EditCommand::RemoveClips {
                ids: vec![ClipId(11)],
            },
        );
        assert_eq!(d.clips.removed[0].id, ClipId(11));
        assert_eq!(d.summary(), "- clip c11 (was on t3 at 0:00:00.000)\n");

        let d = after(
            &p,
            EditCommand::Slip {
                clip: ClipId(10),
                delta: secs(2),
            },
        );
        assert_eq!(d.clips.changed.len(), 1);
        assert_eq!(d.clips.changed[0].fields, ["source_in"]);
        assert_eq!(
            d.summary(),
            "~ clip c10: source_in: 0:00:00.000 \u{2192} 0:00:02.000\n"
        );
    }

    #[test]
    fn split_reports_a_change_and_an_addition() {
        let d = after(
            &base(),
            EditCommand::Split {
                at: secs(4),
                clips: None,
            },
        );
        assert_eq!(d.clips.added.len(), 2);
        assert_eq!(d.clips.changed.len(), 2);
        assert_eq!(d.clips.changed[0].fields, ["duration"]);
        assert!(d.duration_before == d.duration_after);
    }

    #[test]
    fn several_changed_fields_in_declaration_order() {
        let p = base();
        let d = after(
            &p,
            EditCommand::MoveClips {
                ids: vec![ClipId(11)],
                delta: secs(3),
                to_track: Some(A2),
            },
        );
        assert_eq!(d.clips.changed[0].fields, ["track", "timeline_start"]);
    }

    #[test]
    fn track_changes() {
        let p = base();
        let d = after(
            &p,
            EditCommand::AddTrack {
                kind: TrackKind::Audio,
                name: "A3".into(),
                role: None,
                index: None,
            },
        );
        assert_eq!(d.tracks.added.len(), 1);
        assert!(!d.tracks_reordered);
        assert_eq!(
            d.summary(),
            format!("+ track {} \"A3\"\n", d.tracks.added[0].id)
        );

        let d = after(&p, EditCommand::RemoveTrack { id: O1 });
        assert_eq!(d.tracks.removed[0].id, O1);
        assert!(!d.tracks_reordered);
        assert_eq!(d.summary(), "- track t2 \"O1 Overlay\"\n");

        let d = after(
            &p,
            EditCommand::SetTrackMix {
                id: A1,
                muted: Some(true),
                solo: None,
                gain: Some(2.0),
            },
        );
        assert_eq!(d.tracks.changed[0].fields, ["muted", "gain"]);
        assert_eq!(
            d.summary(),
            "~ track t3: muted: false \u{2192} true, gain: 0.00 dB \u{2192} 6.02 dB\n"
        );

        let d = after(&p, EditCommand::MoveTrack { id: A2, index: 0 });
        assert!(d.tracks_reordered && d.tracks.is_empty());
        assert_eq!(d.summary(), "~ tracks reordered\n");
    }

    #[test]
    fn marker_changes() {
        let mut p = base();
        let add = |at, name: &str| EditCommand::AddMarker {
            at: secs(at),
            name: name.into(),
            kind: MarkerKind::Note,
        };
        let d = after(&p, add(3, "Boss"));
        assert_eq!(
            d.summary(),
            format!(
                "+ marker {} \"Boss\" at 0:00:03.000\n",
                d.markers.added[0].id
            )
        );
        run(&mut p, add(3, "Boss"));
        let id = p.markers[0].id;
        let d = after(&p, EditCommand::MoveMarker { id, to: secs(5) });
        assert_eq!(d.markers.changed[0].fields, ["at"]);
        let d = after(&p, EditCommand::DeleteMarker { id });
        assert_eq!(d.summary(), format!("- marker {id} \"Boss\"\n"));
        // A ripple delete moves markers and shortens the timeline.
        let d = after(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(0), secs(2)),
            },
        );
        assert_eq!(d.markers.changed[0].fields, ["at"]);
        assert!(
            d.summary()
                .ends_with("duration 0:00:10.000 -> 0:00:08.000\n")
        );
    }

    #[test]
    fn cut_changes() {
        let mut p = base();
        let cut = NewSuggestedCut {
            source: SourceRange {
                asset: GAME,
                range: Range::new(secs(2), secs(3)),
            },
            reason: "silence".into(),
            confidence: 0.5,
        };
        let d = after(&p, EditCommand::ProposeCuts { cuts: vec![cut] });
        assert_eq!(d.suggested_cuts.added[0].author, Author::User);
        assert!(d.summary().contains("(silence)"));
        run(
            &mut p,
            EditCommand::ProposeCuts {
                cuts: vec![NewSuggestedCut {
                    source: SourceRange {
                        asset: GAME,
                        range: Range::new(secs(2), secs(3)),
                    },
                    reason: "silence".into(),
                    confidence: 0.5,
                }],
            },
        );
        let id = p.suggested_cuts[0].id;
        let d = after(&p, EditCommand::RejectCuts { ids: vec![id] });
        assert_eq!(d.suggested_cuts.changed[0].fields, ["status"]);
        assert_eq!(
            d.suggested_cuts.changed[0].after.status,
            CutStatus::Rejected
        );
        let d = after(&p, EditCommand::ClearPendingCuts { author: None });
        assert_eq!(d.suggested_cuts.removed.len(), 1);
        assert_eq!(d.summary(), format!("- cut {id}\n"));
    }

    #[test]
    fn asset_settings_and_metadata() {
        let p = base();
        let mut extra = p.assets[0].clone();
        extra.id = AssetId(7);
        let d = after(&p, EditCommand::AddAsset { asset: extra });
        assert_eq!(d.summary(), "+ asset a7\n");
        let mut q = p.clone();
        q.settings.width = 1280;
        q.metadata.title = "x".into();
        q.assets[0].cache_key = "new".into();
        let d = diff(&p, &q);
        assert!(d.settings_changed && d.metadata_changed);
        assert_eq!(d.assets.changed[0].fields, ["cache_key"]);
        assert_eq!(
            d.summary(),
            "~ asset a5: cache_key\n~ project settings\n~ project metadata\n"
        );
    }

    #[test]
    fn diff_is_sorted_by_id_and_serializes() {
        let p = base();
        let d = after(
            &p,
            EditCommand::InsertClips {
                clips: vec![
                    clip(30, O1, secs(0), secs(1)),
                    crate::model::Clip {
                        asset: BROLL,
                        ..clip(20, O1, secs(1), secs(1))
                    },
                ],
            },
        );
        let ids: Vec<_> = d.clips.added.iter().map(|c| c.id.0).collect();
        assert_eq!(ids, [20, 30]);
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["clips"]["added"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn r19_track_lines_show_the_values() {
        let p = crate::testutil::project_with_assets();
        let mut q = p.clone();
        q.tracks[2].muted = true;
        q.tracks[2].gain = 0.5;
        let d = diff(&p, &q);
        assert_eq!(
            d.summary(),
            "~ track t3: muted: false \u{2192} true, gain: 0.00 dB \u{2192} -6.02 dB\n"
        );
    }

    #[test]
    fn t11_clip_and_marker_lines_show_values() {
        use crate::model::{MarkerId, MarkerKind};
        let mut p = crate::testutil::project_with_assets();
        crate::testutil::insert(
            &mut p,
            vec![crate::testutil::clip(
                10,
                crate::testutil::V1,
                Ns::ZERO,
                Ns(1_000_000_000),
            )],
        );
        p.markers.push(Marker {
            id: MarkerId(23),
            at: Ns(2_000_000_000),
            name: "x".into(),
            kind: MarkerKind::Note,
        });
        let mut q = p.clone();
        q.clips[0].gain = 0.5;
        q.markers[0].name = "y".into();
        assert_eq!(
            diff(&p, &q).summary(),
            "~ clip c10: gain: 0.00 dB \u{2192} -6.02 dB\n~ marker m23: name: \"x\" \u{2192} \"y\"\n"
        );
    }

    #[test]
    fn t12_tiny_gains_are_distinguishable() {
        assert_eq!(format_gain(10f64.powf(-96.0 / 20.0)), "-96.00 dB");
        assert_eq!(format_gain(0.0), "-inf dB");
        assert_eq!(format_gain(1.0), "0.00 dB");
    }

    #[test]
    fn link_group_prints_without_debug_option() {
        let p = base();
        let mut q = p.clone();
        q.clips[0].link_group = Some(crate::model::LinkId(25));
        let s = diff(&p, &q).summary();
        assert!(s.contains("link: none"), "{s}");
        assert!(!s.contains("Some("), "{s}");
    }
}
