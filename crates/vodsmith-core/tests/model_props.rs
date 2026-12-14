//! Property tests for the edit model (risk 5 in decision 0001).
//!
//! Random projects (1-3 assets, up to ~40 clips with linked A/V, at five frame
//! rates including 29.97 and 59.94) are driven by random sequences of *every*
//! `EditCommand` with random, often invalid, arguments, interleaved with
//! undo, redo, "undo last agent group", group begin/end and clock ticks. After
//! each step:
//!
//! - `check_invariants` holds;
//! - a failed command leaves the project exactly as it was;
//! - the JSON round trip of the project, and of each command and inverse, is
//!   lossless;
//! - `diff` is empty exactly when the content is unchanged;
//! - undo and redo land on the snapshot taken at that point, with groups
//!   behaving as in `journal::stack`.
//!
//! At the end, replaying the applied forward commands from the initial
//! project reproduces the final project, and undoing everything restores the
//! initial one.
//!
//! # Running
//! - `cargo test --release -p vodsmith-core --test model_props` runs the full
//!   suite: 2,000 cases (about 2 s).
//! - Debug builds run 128 cases by default, since unoptimized proptest is
//!   slow: `cargo test -p vodsmith-core` stays quick.
//! - `PROPTEST_CASES=n` overrides either default, e.g.
//!   `PROPTEST_CASES=20000 cargo test --release -p vodsmith-core --test model_props`.
//! - A failing case is minimized and saved in
//!   `tests/model_props.proptest-regressions` (check it in); it is replayed
//!   first on every run.
//!
//! Gains and confidences are generated as multiples of 1/16 so the JSON round
//! trip is exact, and never NaN (which JSON cannot carry).

use std::sync::Arc;

use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;

use vodsmith_core::diff::diff;
use vodsmith_core::edit::{Edge, EditCommand, Executor, normalize};
use vodsmith_core::journal::{GroupId, ManualClock, UndoStack};
use vodsmith_core::model::{
    Asset, AssetId, AudioRole, AudioStreamInfo, Author, Clip, ClipId, CutId, LinkId, MarkerId,
    MarkerKind, NewSuggestedCut, Project, ProjectSettings, SourceRange, TitlePreset, TitleStyle,
    TrackId, TrackKind, VideoStreamInfo,
};
use vodsmith_core::query::check_invariants;
use vodsmith_core::testutil::same_content;
use vodsmith_core::time::{FrameRate, Ns, Range};

// ------------------------------------------------------------- projects

const RATES: [(u32, u32); 5] = [(24, 1), (30, 1), (30000, 1001), (60, 1), (60000, 1001)];

#[derive(Clone, Debug)]
struct GroupSpec {
    asset: u8,
    gap: u8,
    dur: u8,
    src_secs: u8,
    a1: bool,
    a2: bool,
    link: bool,
}

#[derive(Clone, Debug)]
struct ProjectSpec {
    rate: u8,
    /// (seconds beyond 70, has a second audio stream)
    assets: Vec<(u8, bool)>,
    groups: Vec<GroupSpec>,
    overlay: Option<(u8, u8)>,
    /// (frame, is a chapter)
    markers: Vec<(u16, bool)>,
}

fn project_spec() -> impl Strategy<Value = ProjectSpec> {
    let group = (
        any::<u8>(),
        // Mostly back to back, so cuts (and transitions) are common.
        prop_oneof![3 => Just(0u8), 1 => 0u8..40],
        10u8..200,
        0u8..40,
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(asset, gap, dur, src_secs, a1, a2, link)| GroupSpec {
            asset,
            gap,
            dur,
            src_secs,
            a1,
            a2,
            link,
        });
    (
        0u8..RATES.len() as u8,
        proptest::collection::vec((0u8..60, any::<bool>()), 1..=3),
        proptest::collection::vec(group, 1..=13),
        proptest::option::of((0u8..100, 10u8..200)),
        proptest::collection::vec((0u16..400, any::<bool>()), 0..4),
    )
        .prop_map(|(rate, assets, groups, overlay, markers)| ProjectSpec {
            rate,
            assets,
            groups,
            overlay,
            markers,
        })
}

fn build_project(spec: &ProjectSpec) -> Project {
    let (num, den) = RATES[spec.rate as usize];
    let fps = FrameRate::new(num, den);
    let mut p = Project::new(ProjectSettings::new(fps, 1920, 1080));
    let (v1, o1, a1, a2) = (
        p.tracks[0].id,
        p.tracks[1].id,
        p.tracks[2].id,
        p.tracks[3].id,
    );
    let mut assets = Vec::new();
    for (extra, two_audio) in &spec.assets {
        let id = AssetId(p.alloc_id());
        let audio = (0..if *two_audio { 2 } else { 1 })
            .map(|index| AudioStreamInfo {
                index,
                title: None,
                channels: 2,
                sample_rate: 48_000,
                role: if index == 0 {
                    AudioRole::Mic
                } else {
                    AudioRole::Game
                },
            })
            .collect::<Vec<_>>();
        p.assets.push(Asset {
            id,
            path: format!("/media/{id}.mkv").into(),
            cache_key: format!("key-{id}"),
            duration: Ns((70 + i64::from(*extra)) * 1_000_000_000),
            video: Some(VideoStreamInfo {
                width: 1920,
                height: 1080,
                fps,
                codec: "h264".into(),
            }),
            audio,
            recorded_at: None,
            content_key: None,
            size: None,
            recorded_start: None,
        });
        assets.push((id, *two_audio));
    }

    let mut cursor = 0i64;
    for g in &spec.groups {
        let (asset, two_audio) = assets[g.asset as usize % assets.len()];
        cursor += i64::from(g.gap);
        let start = fps.frame_to_ns(cursor);
        let dur = fps.frame_to_ns(i64::from(g.dur));
        cursor += i64::from(g.dur);
        let src = fps.frame_to_ns(i64::from(g.src_secs) * 30);
        let mut members = vec![(v1, None)];
        if g.a1 {
            members.push((a1, Some(0)));
        }
        if g.a2 && two_audio {
            members.push((a2, Some(1)));
        }
        let link = (g.link && members.len() >= 2).then(|| LinkId(p.alloc_id()));
        for (track, stream_index) in members {
            let id = ClipId(p.alloc_id());
            p.clips.push(Clip {
                id,
                track,
                asset,
                stream_index,
                source_in: src,
                duration: dur,
                timeline_start: start,
                gain: 1.0,
                fade_in: Ns::ZERO,
                fade_out: Ns::ZERO,
                link_group: link,
                label: None,
                content: vodsmith_core::model::ClipContent::Media,
                speed: Default::default(),
                speed_audio: Default::default(),
                jl: Default::default(),
            });
        }
    }
    if let Some((start, dur)) = spec.overlay {
        let id = ClipId(p.alloc_id());
        p.clips.push(Clip {
            id,
            track: o1,
            asset: assets[0].0,
            stream_index: None,
            source_in: Ns::ZERO,
            duration: fps.frame_to_ns(i64::from(dur)),
            timeline_start: fps.frame_to_ns(i64::from(start)),
            gain: 1.0,
            fade_in: Ns::ZERO,
            fade_out: Ns::ZERO,
            link_group: None,
            label: None,
            content: vodsmith_core::model::ClipContent::Media,
            speed: Default::default(),
            speed_audio: Default::default(),
            jl: Default::default(),
        });
    }
    for (frame, chapter) in &spec.markers {
        let id = MarkerId(p.alloc_id());
        p.markers.push(vodsmith_core::model::Marker {
            id,
            at: fps.frame_to_ns(i64::from(*frame)),
            name: format!("M{id}"),
            kind: if *chapter {
                MarkerKind::Chapter
            } else {
                MarkerKind::Note
            },
        });
    }
    normalize(&mut p);
    check_invariants(&p).expect("generated project is valid");
    p
}

// ------------------------------------------------------------- commands

/// Raw material for a command; turned into a real one against the current
/// project so that ids refer to things that exist (most of the time).
#[derive(Clone, Debug)]
enum Spec {
    Split(u16, bool, u8),
    Trim(u8, bool, u16, bool),
    Move(u8, i16, u8),
    RippleDelete(u16, u16),
    RippleDeleteClips(u8, u8),
    Lift(u8),
    Slip(u8, i16),
    Duplicate(u8, Option<u16>),
    Link(u8, u8),
    Unlink(u8),
    AddAsset(u8),
    RemoveAsset(u8),
    InsertClip(u8, u16, u16),
    RemoveClips(u8, u8),
    ReplaceClips(u8, i8),
    AddTrack(u8, bool, bool, Option<u8>),
    RestoreTrack(u8, u8, bool),
    RemoveTrack(u8),
    RenameTrack(u8, bool),
    MoveTrack(u8, u8),
    SetTrackMix(u8, Option<bool>, Option<bool>, Option<u8>),
    SetClipAudio(u8, u8, Option<u8>, Option<u16>, Option<u16>),
    /// (clip pick, count, fade in, fade out)
    SetClipFades(u8, u8, Option<u16>, Option<u16>),
    /// (pair pick, dissolve, frames)
    AddTransition(u8, bool, u16),
    /// (transition pick, kind, frames)
    SetTransition(u8, Option<bool>, Option<u16>),
    RemoveTransition(u8),
    /// (start frame, length frames, captions, length limit in seconds)
    AddShort(u16, u16, bool, Option<u8>),
    /// (short pick, rename, new range as start and length frames, captions
    /// change: 0 keep, 1 set, 2 off)
    EditShort(u8, Option<u8>, Option<(u16, u16)>, u8),
    /// (short pick, keys as (frame, sixteenths of the frame width))
    SetCropKeys(u8, Vec<(u16, u8)>),
    RemoveShort(u8),
    /// (short pick): rewrites the name through the primitive
    ReplaceShorts(u8),
    /// (owner is a clip, owner pick, gain in sixteenths, position)
    AddEffect(bool, u8, u8, Option<u8>),
    /// (effect pick, enabled, gain in sixteenths)
    EditEffect(u8, Option<bool>, Option<u8>),
    /// (effect pick, keys as (frame, sixteenths of unity gain))
    SetEffectKeys(u8, Vec<(u16, u8)>),
    RemoveEffect(u8),
    MoveEffect(u8, u8),
    /// (clip pick, speed pick, audio pick): clip speed
    SetClipSpeed(u8, u8, u8),
    /// (clip pick, frames, lead or tail): J and L cuts
    AudioCut(u8, i16, bool),
    /// (effect pick): rewrites the list through the primitive
    ReplaceEffects(u8),
    AddMarker(u16, bool, bool),
    RenameMarker(u8, bool),
    MoveMarker(u8, u16),
    DeleteMarker(u8),
    SetMarkerKind(u8, bool),
    ReplaceMarkers(u8, u16),
    ProposeCuts(Vec<(u8, u8, u8, u8)>),
    AcceptCuts(u8, u8),
    RejectCuts(u8, u8),
    ClearPendingCuts(Option<bool>),
    ReplaceCuts(u8),
    /// (track pick, start frame, length frames, text kind, size, preset)
    AddTitle(u8, u16, u16, u8, u16, u8),
    /// (title pick, text kind, size, preset)
    EditTitle(u8, Option<u8>, Option<u16>, u8),
    Batch(Vec<Spec>),
}

/// Commands whose arguments are ids and times, so they stay meaningful inside a
/// `Batch` built against the state before the batch.
fn high_level_spec() -> impl Strategy<Value = Spec> {
    let a = any::<u8>();
    prop_oneof![
        (0u16..450, any::<bool>(), a).prop_map(|(a, b, c)| Spec::Split(a, b, c)),
        (a, any::<bool>(), 0u16..450, any::<bool>())
            .prop_map(|(a, b, c, d)| Spec::Trim(a, b, c, d)),
        (a, -200i16..200, a).prop_map(|(a, b, c)| Spec::Move(a, b, c)),
        (0u16..450, 1u16..120).prop_map(|(a, b)| Spec::RippleDelete(a, b)),
        (a, a).prop_map(|(a, b)| Spec::RippleDeleteClips(a, b)),
        a.prop_map(Spec::Lift),
        (a, -90i16..90).prop_map(|(a, b)| Spec::Slip(a, b)),
        (a, a, a).prop_map(|(a, b, c)| Spec::SetClipSpeed(a, b, c)),
        (a, -45i16..90, any::<bool>()).prop_map(|(a, b, c)| Spec::AudioCut(a, b, c)),
        (a, 0i16..90, any::<bool>()).prop_map(|(a, b, c)| Spec::AudioCut(a, b, c)),
        (a, proptest::option::of(0u16..450)).prop_map(|(a, b)| Spec::Duplicate(a, b)),
        (a, a).prop_map(|(a, b)| Spec::Link(a, b)),
        a.prop_map(Spec::Unlink),
        a.prop_map(Spec::AddAsset),
        a.prop_map(Spec::RemoveAsset),
        (a, 0u16..450, 1u16..120).prop_map(|(a, b, c)| Spec::InsertClip(a, b, c)),
        (a, any::<bool>(), any::<bool>(), proptest::option::of(a))
            .prop_map(|(a, b, c, d)| Spec::AddTrack(a, b, c, d)),
        a.prop_map(Spec::RemoveTrack),
        (a, any::<bool>()).prop_map(|(a, b)| Spec::RenameTrack(a, b)),
        (a, a).prop_map(|(a, b)| Spec::MoveTrack(a, b)),
        (
            a,
            proptest::option::of(any::<bool>()),
            proptest::option::of(any::<bool>()),
            proptest::option::of(0u8..72)
        )
            .prop_map(|(a, b, c, d)| Spec::SetTrackMix(a, b, c, d)),
        (
            a,
            0u8..4,
            proptest::option::of(0u8..72),
            proptest::option::of(0u16..300),
            proptest::option::of(0u16..300)
        )
            .prop_map(|(a, b, c, d, e)| Spec::SetClipAudio(a, b, c, d, e)),
        (
            a,
            0u8..3,
            proptest::option::of(0u16..300),
            proptest::option::of(0u16..300)
        )
            .prop_map(|(a, b, c, d)| Spec::SetClipFades(a, b, c, d)),
        (a, any::<bool>(), 0u16..200).prop_map(|(a, b, c)| Spec::AddTransition(a, b, c)),
        (
            a,
            proptest::option::of(any::<bool>()),
            proptest::option::of(0u16..200)
        )
            .prop_map(|(a, b, c)| Spec::SetTransition(a, b, c)),
        a.prop_map(Spec::RemoveTransition),
        (
            0u16..450,
            1u16..700,
            any::<bool>(),
            proptest::option::of(1u8..90)
        )
            .prop_map(|(a, b, c, d)| Spec::AddShort(a, b, c, d)),
        (
            a,
            proptest::option::of(a),
            proptest::option::of((0u16..450, 1u16..700)),
            0u8..3
        )
            .prop_map(|(a, b, c, d)| Spec::EditShort(a, b, c, d)),
        (a, proptest::collection::vec((0u16..700, 0u8..=16), 0..5))
            .prop_map(|(a, b)| Spec::SetCropKeys(a, b)),
        a.prop_map(Spec::RemoveShort),
        (any::<bool>(), a, 0u8..72, proptest::option::of(0u8..4))
            .prop_map(|(a, b, c, d)| Spec::AddEffect(a, b, c, d)),
        (
            a,
            proptest::option::of(any::<bool>()),
            proptest::option::of(0u8..72)
        )
            .prop_map(|(a, b, c)| Spec::EditEffect(a, b, c)),
        (a, proptest::collection::vec((0u16..450, 0u8..=64), 0..5))
            .prop_map(|(a, b)| Spec::SetEffectKeys(a, b)),
        a.prop_map(Spec::RemoveEffect),
        (a, 0u8..4).prop_map(|(a, b)| Spec::MoveEffect(a, b)),
        (0u16..450, any::<bool>(), any::<bool>()).prop_map(|(a, b, c)| Spec::AddMarker(a, b, c)),
        (0u16..450, any::<bool>()).prop_map(|(a, b)| Spec::AddMarker(a, b, false)),
        (a, any::<bool>()).prop_map(|(a, b)| Spec::RenameMarker(a, b)),
        (a, 0u16..450).prop_map(|(a, b)| Spec::MoveMarker(a, b)),
        a.prop_map(Spec::DeleteMarker),
        (a, any::<bool>()).prop_map(|(a, b)| Spec::SetMarkerKind(a, b)),
        proptest::collection::vec((a, a, a, 0u8..18), 1..4).prop_map(Spec::ProposeCuts),
        proptest::collection::vec((a, a, 0u8..120, 0u8..16), 1..4).prop_map(Spec::ProposeCuts),
        (a, a).prop_map(|(a, b)| Spec::AcceptCuts(a, b)),
        (a, a).prop_map(|(a, b)| Spec::AcceptCuts(a, b)),
        (a, a).prop_map(|(a, b)| Spec::RejectCuts(a, b)),
        proptest::option::of(any::<bool>()).prop_map(Spec::ClearPendingCuts),
        (a, 0u16..450, 0u16..120, 0u8..8, 0u16..420, a)
            .prop_map(|(a, b, c, d, e, f)| Spec::AddTitle(a, b, c, d, e, f)),
        (
            a,
            proptest::option::of(0u8..8),
            proptest::option::of(0u16..420),
            a
        )
            .prop_map(|(a, b, c, d)| Spec::EditTitle(a, b, c, d)),
    ]
}

/// The low-level primitives (inverses), built from the current state's exact
/// values, so never inside a batch.
fn primitive_spec() -> impl Strategy<Value = Spec> {
    let a = any::<u8>();
    prop_oneof![
        (a, any::<i8>()).prop_map(|(a, b)| Spec::ReplaceClips(a, b)),
        (a, a).prop_map(|(a, b)| Spec::RemoveClips(a, b)),
        (a, a, any::<bool>()).prop_map(|(a, b, c)| Spec::RestoreTrack(a, b, c)),
        (a, 0u16..450).prop_map(|(a, b)| Spec::ReplaceMarkers(a, b)),
        a.prop_map(Spec::ReplaceShorts),
        a.prop_map(Spec::ReplaceEffects),
        a.prop_map(Spec::ReplaceCuts),
    ]
}

fn spec() -> impl Strategy<Value = Spec> {
    prop_oneof![
        12 => high_level_spec(),
        2 => primitive_spec(),
        1 => proptest::collection::vec(high_level_spec(), 1..4).prop_map(Spec::Batch),
    ]
}

/// Title text: empty and over-long values are error cases.
fn title_text(kind: u8) -> String {
    match kind % 8 {
        0 => String::new(),
        1 => "x".repeat(501),
        k => format!("Title {k}"),
    }
}

/// Sizes outside 8..=400 are error cases.
fn title_style(size: u16, preset: u8) -> TitleStyle {
    TitleStyle {
        preset: [
            TitlePreset::LowerThird,
            TitlePreset::Center,
            TitlePreset::Top,
        ][preset as usize % 3],
        size: size.into(),
        place: None,
    }
}

/// Picks `items[i % len]`, or `None` if empty.
fn pick<T>(items: &[T], i: u8) -> Option<&T> {
    (!items.is_empty()).then(|| &items[i as usize % items.len()])
}

fn build(spec: &Spec, p: &Project) -> Option<EditCommand> {
    let fps = p.settings.fps;
    let t = |n: i64| fps.frame_to_ns(n);
    let author = |b: bool| if b { Author::Agent } else { Author::User };
    // One in 32 ids is made up, to exercise the "unknown id" paths.
    let clip = |i: u8| -> ClipId {
        if i % 32 == 31 || p.clips.is_empty() {
            ClipId(9999)
        } else {
            p.clips[i as usize % p.clips.len()].id
        }
    };
    let track = |i: u8| -> TrackId {
        if i % 32 == 31 || p.tracks.is_empty() {
            TrackId(9999)
        } else {
            p.tracks[i as usize % p.tracks.len()].id
        }
    };
    let short = |i: u8| pick(&p.shorts, i).map_or(vodsmith_core::model::ShortId(9999), |s| s.id);
    let marker = |i: u8| -> MarkerId { pick(&p.markers, i).map_or(MarkerId(9999), |m| m.id) };
    let cut = |i: u8| -> CutId { pick(&p.suggested_cuts, i).map_or(CutId(9999), |c| c.id) };
    let gain = |n: u8| f64::from(n) / 16.0;
    Some(match spec {
        Spec::Split(at, all, i) => EditCommand::Split {
            at: t((*at).into()),
            clips: if *all { None } else { Some(vec![clip(*i)]) },
        },
        Spec::SetClipSpeed(i, sp, au) => {
            const SPEEDS: [(i64, i64); 9] = [
                (1, 1),
                (2, 1),
                (4, 1),
                (8, 1),
                (1, 2),
                (1, 4),
                (3, 2),
                (16, 1),
                (5, 3),
            ];
            let (n, d) = SPEEDS[*sp as usize % SPEEDS.len()];
            EditCommand::SetClipSpeed {
                clips: vec![clip(*i)],
                speed: vodsmith_core::time::Speed::new(n, d).expect("legal speed"),
                audio: match au % 3 {
                    0 => vodsmith_core::model::SpeedAudio::Auto,
                    1 => vodsmith_core::model::SpeedAudio::Keep,
                    _ => vodsmith_core::model::SpeedAudio::Mute,
                },
            }
        }
        Spec::AudioCut(i, frames, lead) => {
            if *lead {
                EditCommand::SetAudioLead {
                    clip: clip(*i),
                    lead: t((*frames).into()),
                }
            } else {
                EditCommand::SetAudioTail {
                    clip: clip(*i),
                    tail: t((*frames).into()),
                }
            }
        }
        Spec::Trim(i, out, to, ripple) => EditCommand::Trim {
            clip: clip(*i),
            edge: if *out { Edge::Out } else { Edge::In },
            to: t((*to).into()),
            ripple: *ripple,
        },
        Spec::Move(i, d, tr) => EditCommand::MoveClips {
            ids: vec![clip(*i)],
            delta: t((*d).into()),
            to_track: (tr % 4 == 0).then(|| track(*tr / 4)),
        },
        Spec::RippleDelete(a, len) => EditCommand::RippleDelete {
            range: Range::new(t((*a).into()), t(i64::from(*a) + i64::from(*len))),
        },
        Spec::RippleDeleteClips(a, b) => EditCommand::RippleDeleteClips {
            ids: vec![clip(*a), clip(*b)],
        },
        Spec::Lift(i) => EditCommand::Lift {
            ids: vec![clip(*i)],
        },
        Spec::Slip(i, d) => EditCommand::Slip {
            clip: clip(*i),
            delta: t((*d).into()),
        },
        Spec::Duplicate(i, at) => EditCommand::Duplicate {
            ids: vec![clip(*i)],
            at: at.map(|a| t(a.into())),
        },
        Spec::Link(a, b) => {
            // Three times in four, link with a clip that can be linked to.
            let first = clip(*a);
            let partners: Vec<ClipId> = p.clip(first).map_or(Vec::new(), |c| {
                p.clips
                    .iter()
                    .filter(|o| {
                        o.id != c.id
                            && o.track != c.track
                            && (o.timeline_start, o.duration) == (c.timeline_start, c.duration)
                    })
                    .map(|o| o.id)
                    .collect()
            });
            let second = match pick(&partners, *b) {
                Some(id) if b % 4 != 0 => *id,
                _ => clip(*b),
            };
            EditCommand::Link {
                ids: vec![first, second],
            }
        }
        Spec::Unlink(i) => EditCommand::Unlink {
            ids: vec![clip(*i)],
        },
        Spec::AddAsset(i) => {
            let mut a = pick(&p.assets, *i)?.clone();
            // Mostly a fresh id, sometimes a clash.
            a.id = AssetId(if i % 8 == 0 { a.id.0 } else { p.next_id });
            EditCommand::AddAsset { asset: a }
        }
        Spec::RemoveAsset(i) => EditCommand::RemoveAsset {
            id: pick(&p.assets, *i).map_or(AssetId(9999), |a| a.id),
        },
        Spec::InsertClip(i, start, dur) => {
            let tr = pick(&p.tracks, *i)?;
            let asset = pick(&p.assets, *i / 7)?;
            let stream_index = (tr.kind == TrackKind::Audio)
                .then(|| asset.audio.get(*i as usize % 2).map(|a| a.index))
                .flatten();
            EditCommand::InsertClips {
                clips: vec![Clip {
                    id: ClipId(p.next_id),
                    track: tr.id,
                    asset: asset.id,
                    stream_index,
                    source_in: t(i64::from(*i)),
                    duration: t((*dur).into()),
                    timeline_start: t((*start).into()),
                    gain: 1.0,
                    fade_in: Ns::ZERO,
                    fade_out: Ns::ZERO,
                    link_group: None,
                    label: Some("new".into()),
                    content: vodsmith_core::model::ClipContent::Media,
                    speed: Default::default(),
                    speed_audio: Default::default(),
                    jl: Default::default(),
                }],
            }
        }
        // The raw primitives do not repair link groups (they are inverses,
        // not user operations), so they are only generated in ways that keep
        // the invariants: unlinked clips for removal, label-only changes for
        // linked ones. `Lift` and friends cover linked clips.
        Spec::RemoveClips(a, b) => EditCommand::RemoveClips {
            ids: [*a, *b]
                .into_iter()
                .map(clip)
                .filter(|id| p.clip(*id).is_none_or(|c| c.link_group.is_none()))
                .collect(),
        },
        Spec::ReplaceClips(i, d) => {
            let c = pick(&p.clips, *i)?;
            let moved = Clip {
                timeline_start: c.timeline_start + t(i64::from(*d)),
                ..c.clone()
            };
            EditCommand::ReplaceClips {
                remove: vec![c.id],
                insert: vec![if c.link_group.is_some() {
                    Clip {
                        label: Some("relabelled".into()),
                        ..c.clone()
                    }
                } else {
                    moved
                }],
            }
        }
        Spec::AddTrack(kind, empty, role, index) => EditCommand::AddTrack {
            kind: [TrackKind::Video, TrackKind::Audio, TrackKind::Overlay][*kind as usize % 3],
            name: if *empty { " ".into() } else { "New".into() },
            role: (*role).then_some(AudioRole::Music),
            index: index.map(|i| i as usize % (p.tracks.len() + 2)),
        },
        Spec::RestoreTrack(i, index, fresh) => {
            let mut tr = pick(&p.tracks, *i)?.clone();
            if *fresh {
                tr.id = TrackId(p.next_id);
            }
            EditCommand::RestoreTrack {
                track: tr,
                index: *index as usize % (p.tracks.len() + 2),
            }
        }
        Spec::RemoveTrack(i) => EditCommand::RemoveTrack { id: track(*i) },
        Spec::RenameTrack(i, empty) => EditCommand::RenameTrack {
            id: track(*i),
            name: if *empty { "".into() } else { format!("T{i}") },
        },
        Spec::MoveTrack(i, to) => EditCommand::MoveTrack {
            id: track(*i),
            index: *to as usize % (p.tracks.len() + 1),
        },
        Spec::SetTrackMix(i, muted, solo, g) => EditCommand::SetTrackMix {
            id: track(*i),
            muted: *muted,
            solo: *solo,
            gain: g.map(gain),
        },
        Spec::SetClipAudio(i, n, g, fi, fo) => EditCommand::SetClipAudio {
            ids: {
                // Mostly audio clips: video ones are only an error case.
                let audio: Vec<ClipId> = p
                    .clips
                    .iter()
                    .filter(|c| c.stream_index.is_some())
                    .map(|c| c.id)
                    .collect();
                (0..=*n)
                    .map(|k| match pick(&audio, i.wrapping_add(k)) {
                        Some(id) if k % 4 != 3 => *id,
                        _ => clip(i.wrapping_add(k)),
                    })
                    .collect()
            },
            gain: g.map(gain),
            fade_in: fi.map(|f| t(f.into())),
            fade_out: fo.map(|f| t(f.into())),
        },
        Spec::SetClipFades(i, n, fi, fo) => EditCommand::SetClipFades {
            clips: {
                // Mostly video and overlay clips: audio ones are an error case.
                let non_audio: Vec<ClipId> = p
                    .clips
                    .iter()
                    .filter(|c| c.stream_index.is_none())
                    .map(|c| c.id)
                    .collect();
                (0..=*n)
                    .map(|k| match pick(&non_audio, i.wrapping_add(k)) {
                        Some(id) if k % 4 != 3 => *id,
                        _ => clip(i.wrapping_add(k)),
                    })
                    .collect()
            },
            fade_in: fi.map(|f| t(f.into())),
            fade_out: fo.map(|f| t(f.into())),
        },
        Spec::AddTransition(i, dissolve, n) => {
            // Mostly a real cut; one in eight any two clips (error paths).
            let cuts: Vec<(TrackId, ClipId, ClipId)> = p
                .clips
                .windows(2)
                .filter(|w| {
                    w[0].track == w[1].track
                        && w[0].timeline_end_on(fps) == w[1].timeline_start
                        && p.track(w[0].track)
                            .is_some_and(|tr| tr.kind == TrackKind::Video)
                })
                .map(|w| (w[0].track, w[0].id, w[1].id))
                .collect();
            let (track, left, right) = match pick(&cuts, *i) {
                Some(c) if i % 8 != 7 => *c,
                _ => (track(*i), clip(*i), clip(i.wrapping_add(1))),
            };
            EditCommand::AddTransition {
                track,
                left,
                right,
                kind: if *dissolve {
                    vodsmith_core::model::TransitionKind::Dissolve
                } else {
                    vodsmith_core::model::TransitionKind::DipToBlack
                },
                duration: t((*n).into()),
            }
        }
        Spec::SetTransition(i, kind, n) => EditCommand::SetTransition {
            id: pick(&p.transitions, *i).map_or(vodsmith_core::model::TransitionId(9999), |x| x.id),
            kind: kind.map(|d| {
                if d {
                    vodsmith_core::model::TransitionKind::Dissolve
                } else {
                    vodsmith_core::model::TransitionKind::DipToBlack
                }
            }),
            duration: n.map(|n| t(n.into())),
        },
        Spec::RemoveTransition(i) => EditCommand::RemoveTransition {
            id: pick(&p.transitions, *i).map_or(vodsmith_core::model::TransitionId(9999), |x| x.id),
        },
        Spec::AddShort(start, len, captions, limit) => EditCommand::AddShort {
            name: format!("S{start}-{len}"),
            range: Range::new(t((*start).into()), t(i64::from(*start) + i64::from(*len))),
            captions: captions.then(vodsmith_core::model::CaptionStyle::default),
            max_len: limit.map(|s| Ns(i64::from(s) * 1_000_000_000)),
        },
        Spec::EditShort(i, name, range, captions) => EditCommand::EditShort {
            id: short(*i),
            name: name.map(|n| {
                if n % 5 == 0 {
                    "bad/name".into()
                } else {
                    format!("E{n}")
                }
            }),
            range: range.map(|(s, l)| Range::new(t(s.into()), t(i64::from(s) + i64::from(l)))),
            captions: match captions {
                0 => None,
                1 => Some(vodsmith_core::edit::CaptionsEdit::Set(
                    vodsmith_core::model::CaptionStyle::default(),
                )),
                _ => Some(vodsmith_core::edit::CaptionsEdit::Off),
            },
            max_len: None,
            hide_titles: None,
        },
        Spec::SetCropKeys(i, keys) => EditCommand::SetCropKeys {
            id: short(*i),
            keys: keys
                .iter()
                .map(|(at, x)| vodsmith_core::model::CropKey {
                    at: t((*at).into()),
                    x: f64::from(*x) / 16.0,
                })
                .collect(),
        },
        Spec::RemoveShort(i) => EditCommand::RemoveShort { id: short(*i) },
        Spec::ReplaceShorts(i) => {
            let s = pick(&p.shorts, *i)?;
            EditCommand::ReplaceShorts {
                remove: vec![s.id],
                insert: vec![vodsmith_core::model::Short {
                    name: format!("{}!", s.name),
                    ..s.clone()
                }],
            }
        }
        Spec::AddEffect(on_clip, i, g, index) => {
            // Mostly audio owners: the rest is the "does not fit" error path.
            use vodsmith_core::model::{EffectOwner, EffectParams, GainParams};
            let owner = if *on_clip {
                let audio: Vec<ClipId> = p
                    .clips
                    .iter()
                    .filter(|c| c.stream_index.is_some())
                    .map(|c| c.id)
                    .collect();
                EffectOwner::Clip(match pick(&audio, *i) {
                    Some(id) if i % 8 != 7 => *id,
                    _ => clip(*i),
                })
            } else {
                let audio: Vec<TrackId> = p
                    .tracks
                    .iter()
                    .filter(|tr| tr.kind == TrackKind::Audio)
                    .map(|tr| tr.id)
                    .collect();
                EffectOwner::Track(match pick(&audio, *i) {
                    Some(id) if i % 8 != 7 => *id,
                    _ => track(*i),
                })
            };
            EditCommand::AddEffect {
                owner,
                params: EffectParams::Gain(GainParams { gain: gain(*g) }),
                index: index.map(usize::from),
            }
        }
        Spec::EditEffect(i, enabled, g) => EditCommand::EditEffect {
            id: pick(&p.effects, *i).map_or(vodsmith_core::model::EffectId(9999), |e| e.id),
            enabled: *enabled,
            params: g.map(|g| {
                vodsmith_core::model::EffectParams::Gain(vodsmith_core::model::GainParams {
                    gain: gain(g),
                })
            }),
        },
        Spec::SetEffectKeys(i, keys) => EditCommand::SetEffectKeys {
            id: pick(&p.effects, *i).map_or(vodsmith_core::model::EffectId(9999), |e| e.id),
            param: vodsmith_core::model::EffectParam::Gain,
            keys: keys
                .iter()
                .map(|(at, v)| vodsmith_core::model::Key {
                    at: t((*at).into()),
                    value: f64::from(*v) / 16.0,
                })
                .collect(),
        },
        Spec::RemoveEffect(i) => EditCommand::RemoveEffect {
            id: pick(&p.effects, *i).map_or(vodsmith_core::model::EffectId(9999), |e| e.id),
        },
        Spec::MoveEffect(i, to) => EditCommand::MoveEffect {
            id: pick(&p.effects, *i).map_or(vodsmith_core::model::EffectId(9999), |e| e.id),
            index: usize::from(*to),
        },
        Spec::ReplaceEffects(i) => {
            let e = pick(&p.effects, *i)?;
            let mut effects = p.effects.clone();
            effects.retain(|x| x.id != e.id);
            effects.push(vodsmith_core::model::Effect {
                enabled: !e.enabled,
                ..e.clone()
            });
            EditCommand::ReplaceEffects { effects }
        }
        Spec::AddMarker(at, chapter, empty) => EditCommand::AddMarker {
            at: t((*at).into()),
            name: if *empty { "".into() } else { "Marker".into() },
            kind: if *chapter {
                MarkerKind::Chapter
            } else {
                MarkerKind::Note
            },
        },
        Spec::RenameMarker(i, empty) => EditCommand::RenameMarker {
            id: marker(*i),
            name: if *empty { "".into() } else { format!("M{i}") },
        },
        Spec::MoveMarker(i, to) => EditCommand::MoveMarker {
            id: marker(*i),
            to: t((*to).into()),
        },
        Spec::DeleteMarker(i) => EditCommand::DeleteMarker { id: marker(*i) },
        Spec::SetMarkerKind(i, chapter) => EditCommand::SetMarkerKind {
            id: marker(*i),
            kind: if *chapter {
                MarkerKind::Chapter
            } else {
                MarkerKind::Note
            },
        },
        Spec::ReplaceMarkers(i, at) => {
            let m = pick(&p.markers, *i)?;
            EditCommand::ReplaceMarkers {
                remove: vec![m.id],
                insert: vec![vodsmith_core::model::Marker {
                    at: t((*at).into()),
                    ..m.clone()
                }],
            }
        }
        Spec::ProposeCuts(items) => EditCommand::ProposeCuts {
            cuts: items
                .iter()
                .filter_map(|(ci, off, len, conf)| {
                    let c = pick(&p.clips, *ci)?;
                    let start =
                        c.source_in + t(i64::from(*off) % (c.duration.0.max(1) / 1_000_000));
                    Some(NewSuggestedCut {
                        source: SourceRange {
                            asset: c.asset,
                            range: Range::new(start, start + t(i64::from(*len) + 1)),
                        },
                        reason: "silence".into(),
                        confidence: f32::from(*conf) / 16.0,
                    })
                })
                .collect(),
        },
        Spec::AcceptCuts(a, b) => EditCommand::AcceptCuts {
            ids: vec![cut(*a), cut(*b)],
        },
        Spec::RejectCuts(a, b) => EditCommand::RejectCuts {
            ids: vec![cut(*a), cut(*b)],
        },
        Spec::ClearPendingCuts(who) => EditCommand::ClearPendingCuts {
            author: who.map(author),
        },
        Spec::ReplaceCuts(i) => {
            let c = pick(&p.suggested_cuts, *i)?;
            EditCommand::ReplaceCuts {
                remove: vec![c.id],
                insert: vec![vodsmith_core::model::SuggestedCut {
                    author: Author::Agent,
                    ..c.clone()
                }],
            }
        }
        Spec::AddTitle(i, start, len, text, size, preset) => {
            // Mostly an overlay track; one in four picks any track (the
            // wrong-kind error path).
            let overlays: Vec<TrackId> = p
                .tracks
                .iter()
                .filter(|tr| tr.kind == TrackKind::Overlay)
                .map(|tr| tr.id)
                .collect();
            let tr = match pick(&overlays, *i) {
                Some(id) if i % 4 != 3 => *id,
                _ => track(*i),
            };
            EditCommand::AddTitle {
                track: tr,
                range: Range::new(t((*start).into()), t(i64::from(*start) + i64::from(*len))),
                text: title_text(*text),
                style: title_style(*size, *preset),
            }
        }
        Spec::EditTitle(i, text, size, preset) => {
            let titles: Vec<ClipId> = p
                .clips
                .iter()
                .filter(|c| c.is_title())
                .map(|c| c.id)
                .collect();
            EditCommand::EditTitle {
                clip: match pick(&titles, *i) {
                    Some(id) if i % 8 != 7 => *id,
                    _ => clip(*i),
                },
                text: text.map(title_text),
                style: size.map(|s| title_style(s, *preset)),
            }
        }
        Spec::Batch(specs) => EditCommand::Batch {
            commands: specs.iter().filter_map(|s| build(s, p)).collect(),
        },
    })
}

// ------------------------------------------------------------ operations

#[derive(Clone, Debug)]
enum Op {
    Cmd(Spec, bool),
    Undo,
    Redo,
    UndoAgentGroup,
    Begin(bool),
    End,
    Tick(u32),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        8 => (spec(), any::<bool>()).prop_map(|(s, a)| Op::Cmd(s, a)),
        2 => Just(Op::Undo),
        2 => Just(Op::Redo),
        1 => Just(Op::UndoAgentGroup),
        1 => any::<bool>().prop_map(Op::Begin),
        1 => Just(Op::End),
        1 => (0u32..90_000).prop_map(Op::Tick),
    ]
}

fn json_round_trip<T>(value: &T, what: &str)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let json = serde_json::to_string(value).unwrap();
    let back: T = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{what}: {e}\n{json}"));
    assert_eq!(&back, value, "{what} JSON round trip");
}

fn run_ops(project: ProjectSpec, ops: Vec<Op>) {
    let initial = build_project(&project);
    let mut p = initial.clone();
    let clock = Arc::new(ManualClock::new(0));
    let mut stack = UndoStack::with_clock(clock.clone());
    // The reference: a snapshot per applied entry.
    let mut states = vec![initial.clone()];
    let mut groups: Vec<Option<GroupId>> = Vec::new();
    let mut authors: Vec<Author> = Vec::new();
    let mut cursor = 0usize;
    let mut open: Vec<GroupId> = Vec::new();

    let step_start = |groups: &[Option<GroupId>], cursor: usize| {
        let mut s = cursor - 1;
        if let Some(g) = groups[s] {
            while s > 0 && groups[s - 1] == Some(g) {
                s -= 1;
            }
        }
        s
    };
    let step_end = |groups: &[Option<GroupId>], cursor: usize| {
        let mut e = cursor + 1;
        if let Some(g) = groups[cursor] {
            while e < groups.len() && groups[e] == Some(g) {
                e += 1;
            }
        }
        e
    };
    let author = |a: bool| if a { Author::Agent } else { Author::User };

    for op in ops {
        match op {
            Op::Cmd(spec, agent) => {
                let Some(cmd) = build(&spec, &p) else {
                    continue;
                };
                json_round_trip(&cmd, "command");
                let before = p.clone();
                match Executor::execute(&mut p, cmd.clone(), author(agent)) {
                    Ok(applied) => {
                        check_invariants(&p)
                            .unwrap_or_else(|e| panic!("{e}\n{cmd:?}\n{:?}", applied.command));
                        json_round_trip(&applied.command, "recorded command");
                        json_round_trip(&applied.inverse, "inverse");
                        json_round_trip(&p, "project");
                        assert_eq!(
                            diff(&before, &p).is_empty(),
                            same_content(&before, &p),
                            "diff emptiness vs content equality for {cmd:?}"
                        );
                        let entry = stack.record(applied).clone();
                        states.truncate(cursor + 1);
                        groups.truncate(cursor);
                        authors.truncate(cursor);
                        states.push(p.clone());
                        groups.push(entry.group);
                        authors.push(entry.author);
                        cursor += 1;
                    }
                    Err(_) => assert_eq!(p, before, "failed command changed the project: {cmd:?}"),
                }
            }
            Op::Undo => {
                let r = stack.undo(&mut p).unwrap();
                if cursor == 0 {
                    assert!(r.is_none());
                } else {
                    assert!(r.is_some());
                    cursor = step_start(&groups, cursor);
                    assert!(same_content(&p, &states[cursor]), "undo mismatch");
                    assert!(diff(&p, &states[cursor]).is_empty());
                }
            }
            Op::Redo => {
                let r = stack.redo(&mut p).unwrap();
                if cursor == groups.len() {
                    assert!(r.is_none());
                } else {
                    assert!(r.is_some());
                    cursor = step_end(&groups, cursor);
                    assert!(same_content(&p, &states[cursor]), "redo mismatch");
                }
            }
            Op::UndoAgentGroup => {
                let allowed = cursor > 0
                    && groups[cursor - 1].is_some()
                    && authors[cursor - 1] == Author::Agent;
                let r = stack.undo_last_agent_group(&mut p);
                assert_eq!(r.is_ok(), allowed);
                if allowed {
                    cursor = step_start(&groups, cursor);
                    assert!(same_content(&p, &states[cursor]));
                }
            }
            Op::Begin(agent) => open.push(stack.begin_group(author(agent), "g")),
            Op::End => {
                if let Some(g) = open.pop() {
                    stack.end_group(g);
                }
            }
            Op::Tick(ms) => clock.advance(i64::from(ms)),
        }
        check_invariants(&p).unwrap_or_else(|e| panic!("{e}\n{p:?}"));
        assert_eq!(stack.cursor(), cursor);
    }

    // Replaying the applied forward commands from the start gives the project.
    let mut replay = initial;
    for e in &stack.entries()[..stack.cursor()] {
        Executor::execute(&mut replay, e.forward.clone(), e.author).unwrap();
    }
    assert!(same_content(&replay, &p), "replay differs");
    assert!(diff(&replay, &p).is_empty());

    // And undoing everything gets back to the start.
    while stack.undo(&mut p).unwrap().is_some() {}
    assert!(same_content(&p, &states[0]));
    assert!(diff(&states[0], &p).is_empty());
}

fn config() -> ProptestConfig {
    let mut config = ProptestConfig::default();
    // `PROPTEST_CASES` (read by `default`) wins; otherwise 2,000 cases in
    // optimized builds and a quick 128 in debug builds.
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = if cfg!(debug_assertions) { 128 } else { 2000 };
    }
    config.failure_persistence = Some(Box::new(FileFailurePersistence::Direct(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/model_props.proptest-regressions"
    ))));
    config
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn every_command_keeps_the_model_sound(
        project in project_spec(),
        ops in proptest::collection::vec(op(), 1..60),
    ) {
        run_ops(project, ops);
    }
}

// ----- speed mapping -----

fn legal_speed() -> impl Strategy<Value = vodsmith_core::time::Speed> {
    (1i64..=64, 1i64..=64).prop_filter_map("legal speed", |(n, d)| {
        vodsmith_core::time::Speed::new(n, d)
    })
}

proptest! {
    #![proptest_config(config())]

    /// Timeline to source to timeline lands within a nanosecond or two of
    /// where it started, and clip positions map monotonically.
    #[test]
    fn speed_mapping_round_trips(
        speed in legal_speed(),
        start in 0i64..10_000_000_000,
        src_in in 0i64..10_000_000_000,
        t in 0i64..100_000_000_000,
    ) {
        use vodsmith_core::model::Clip;
        let mut c: Clip = vodsmith_core::testutil::clip(
            1,
            vodsmith_core::testutil::V1,
            Ns(start),
            Ns(100_000_000_000),
        );
        c.speed = speed;
        c.source_in = Ns(src_in);
        let tl = Ns(start + t);
        let src = c.timeline_to_source(tl);
        let back = c.source_to_timeline(src);
        // Slow-down shrinks into source (lossy); allow the rounding of both
        // legs.
        let tol = speed.den / speed.num + 2;
        prop_assert!((back - tl).0.abs() <= tol, "{tl:?} -> {src:?} -> {back:?} at {speed:?}");
        // Source to timeline to source, for speeds >= 1 where the first leg
        // is the lossy one.
        let s2 = Ns(src_in + t);
        let tl2 = c.source_to_timeline(s2);
        let s3 = c.timeline_to_source(tl2);
        let tol = speed.num / speed.den + 2;
        prop_assert!((s3 - s2).0.abs() <= tol);
        // Monotonic.
        prop_assert!(c.timeline_to_source(Ns(tl.0 + 1)) >= src);
        // Whole-frame lengths: n source frames play for about n / speed
        // frames, and back.
        let n = t / 1_000_000;
        let f = speed.frames_to_timeline(n);
        let b = speed.frames_to_source(f);
        prop_assert!((b - n).abs() <= speed.num / speed.den + 1);
    }
}
