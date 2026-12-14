//! Effects on clips and tracks in the GES timeline.
//!
//! The project stores effects as typed data ([`vodsmith_core::effect`]). This
//! module turns the effects that act on one clip into a [`Plan`]: the
//! `GESEffect` bins to add (their order is the order they are applied in)
//! and, per animatable parameter, the control points to drive the bin's
//! element property with. Planning is pure, so it is unit tested without
//! GStreamer; [`attach`] and [`rewrite`] do the GES part.
//!
//! # What acts on a clip
//! The clip's own effects first, then the effects of its track (a track
//! effect is applied to every clip on the track, like a mixer bus). Track
//! keys are timeline times; they are moved to clip time here
//! (`window_keys`), so one clip sees the part of the curve over itself.
//!
//! # Bindings (the transitions pattern)
//! Every animatable parameter of every effect element gets **one persistent
//! `InterpolationControlSource`**, attached when the element is created,
//! before the clip is first committed. A parameter without keys has one
//! constant point. Edits only rewrite the points ([`rewrite`]); a binding is
//! never replaced or removed on an element that may be streaming:
//! `gst_object_sync_values` walks an element's bindings without a lock, which
//! crashed the pipeline when that was done. `auto-clamp-control-sources` is
//! turned off for the same reason as for fades: GES would rewrite the points
//! on every in-point or duration change.
//!
//! # What changes the element structure
//! The [`Plan::structure`]: which effects, in which order, with which bin.
//! When it differs from what the clip has, the engine removes and adds the
//! whole GES clip (the sync's `readd` path), which is the only moment a
//! binding comes or goes. Everything else (values, keys, and for kinds with
//! `bypass_by_value` the enabled flag) is a point rewrite.
//!
//! # Adding a kind
//! One arm in [`spec_for`]: the bin description and the element property each
//! animatable parameter drives. See `vodsmith_core::effect` for the full list
//! of steps.

use ges::prelude::*;
use gst_controller::prelude::*;
use vodsmith_core::effect::{
    Effect, EffectKind, EffectOwner, EffectParam, EffectParams, EqPreset, NoiseLevel,
    VoiceCleanupParams, window_keys,
};
use vodsmith_core::model::{Clip, EffectId, Project};
use vodsmith_core::time::Ns;

use crate::timeline::{clock, write_points};

/// How the engine builds one kind.
pub(crate) struct KindSpec {
    /// The bin description of the `GESEffect` (like `gst-launch`, no
    /// sources or sinks).
    pub bin: String,
    /// For each animatable parameter, the element property it drives. Every
    /// parameter in the kind's registry entry is listed.
    pub props: &'static [(EffectParam, &'static str)],
}

/// The engine's side of the registry: one arm per kind.
pub(crate) fn spec_for(params: &EffectParams) -> KindSpec {
    match params {
        // `volume` is a GStreamer element whose `volume` property is the
        // linear gain; `direct-absolute` binds it to the value itself.
        EffectParams::Gain(_) => KindSpec {
            bin: "volume".to_string(),
            props: &[(EffectParam::Gain, "volume")],
        },
        // The generated ducking envelope drives a `volume` element the same
        // way; its points are the keys the core regenerates.
        EffectParams::Duck(_) => KindSpec {
            bin: "volume".to_string(),
            props: &[(EffectParam::Duck, "volume")],
        },
        // The voice-over boost is the same, above unity (`volume` takes up
        // to 10x; a boost stops at 4x).
        EffectParams::Boost(_) => KindSpec {
            bin: "volume".to_string(),
            props: &[(EffectParam::Boost, "volume")],
        },
        EffectParams::VoiceCleanup(v) => KindSpec {
            bin: voice_cleanup_bin(v),
            props: &[],
        },
        // The bin depends on the frame size and the bindings are derived
        // from the box; `plan_one` builds both (see `censor`).
        EffectParams::Censor(c) => KindSpec {
            bin: crate::censor::bin(c, (1920, 1080), (1920, 1080)),
            props: &[],
        },
        // A zoom is no `GESEffect`: it drives the clip's own positioner
        // (see `zoom`), so it never reaches `plan_one`.
        EffectParams::Zoom(_) => KindSpec {
            bin: "identity".to_string(),
            props: &[],
        },
        // `videobalance` does brightness, contrast, saturation and hue;
        // `gamma` the fifth. Both work in place.
        EffectParams::Colour(_) => KindSpec {
            bin: "videobalance ! gamma".to_string(),
            props: &[
                (EffectParam::ColourBrightness, "brightness"),
                (EffectParam::ColourContrast, "contrast"),
                (EffectParam::ColourSaturation, "saturation"),
                (EffectParam::ColourHue, "hue"),
                (EffectParam::ColourGamma, "gamma"),
            ],
        },
    }
}

/// The bin of a voice cleanup: noise suppression, gate, EQ, compressor, in
/// that order, each stage only when asked for (an all-off chain is
/// `identity`).
///
/// `webrtcdsp` only takes 8/16/32/48 kHz S16LE (interleaved) or F32LE
/// (planar) and works in 10 ms frames, so it is wrapped in
/// `audioconvert ! audioresample ! capsfilter ! webrtcdsp !
/// audioconvert ! audioresample` and fixed to 48 kHz S16LE. Only noise
/// suppression runs: echo cancel (and so the echo probe), gain control, the
/// high-pass filter and voice detection are off.
fn voice_cleanup_bin(v: &VoiceCleanupParams) -> String {
    let mut stages: Vec<String> = Vec::new();
    if v.noise != NoiseLevel::Off {
        let level = match v.noise {
            NoiseLevel::Off | NoiseLevel::Low => "low",
            NoiseLevel::Moderate => "moderate",
            NoiseLevel::High => "high",
            NoiseLevel::VeryHigh => "very-high",
        };
        stages.push(format!(
            "audioconvert ! audioresample ! \
             capsfilter caps=audio/x-raw,format=S16LE,layout=interleaved,rate=48000 ! \
             webrtcdsp echo-cancel=false noise-suppression=true noise-suppression-level={level} \
             gain-control=false high-pass-filter=false voice-detection=false ! \
             audioconvert ! audioresample"
        ));
    }
    if v.gate {
        stages.push(format!(
            "audioconvert ! audiodynamic mode=expander threshold={GATE_THRESHOLD} ratio={GATE_RATIO}"
        ));
    }
    if v.eq != EqPreset::Flat {
        let bands: Vec<String> =
            v.eq.bands()
                .iter()
                .enumerate()
                .map(|(i, g)| format!("band{i}={g}"))
                .collect();
        stages.push(format!(
            "audioconvert ! equalizer-10bands {}",
            bands.join(" ")
        ));
    }
    if let Some((threshold, ratio)) = v.compressor.settings() {
        stages.push(format!(
            "audioconvert ! audiodynamic mode=compressor threshold={threshold} ratio={ratio}"
        ));
    }
    if stages.is_empty() {
        return "identity".to_string();
    }
    stages.join(" ! ")
}

/// Gate: an expander below this linear level (about -36 dBFS), by this ratio.
const GATE_THRESHOLD: f64 = 0.015;
const GATE_RATIO: f64 = 4.0;

/// Control points of one bound property, in clip time (the effect element
/// has no in-point, so its time zero is the clip's start).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Binding {
    pub prop: &'static str,
    pub points: Vec<(Ns, f64)>,
}

/// One effect as it is built on one clip.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Planned {
    pub id: EffectId,
    pub kind: EffectKind,
    /// Whether the element passes data through. Only false for a disabled
    /// kind that cannot be neutral by value.
    pub active: bool,
    pub bin: String,
    pub bindings: Vec<Binding>,
}

/// Everything GES must hold for one clip.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Plan {
    pub effects: Vec<Planned>,
}

/// What must match for the GES elements to stay as they are.
pub(crate) type Structure = Vec<(EffectId, String, bool)>;

impl Plan {
    pub fn structure(&self) -> Structure {
        self.effects
            .iter()
            .map(|e| (e.id, e.bin.clone(), e.active))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }
}

/// The effects that act on `clip`, planned. `project` is the effective one
/// (dissolve extensions applied, with the clips' keys shifted along).
pub(crate) fn plan(project: &Project, clip: &Clip) -> Plan {
    let mut effects = Vec::new();
    let own = EffectOwner::Clip(clip.id);
    let track = EffectOwner::Track(clip.track);
    for owner in [own, track] {
        // Censors are effect clips of their own (see `censor`), zooms drive
        // the positioner (see `zoom`).
        for e in project.effects.iter().filter(|e| {
            e.owner == owner && !matches!(e.kind(), EffectKind::Censor | EffectKind::Zoom)
        }) {
            effects.push(plan_one(e, clip));
        }
    }
    Plan { effects }
}

fn plan_one(e: &Effect, clip: &Clip) -> Planned {
    let spec = spec_for(&e.params);
    let info = e.kind().info();
    let off = !e.enabled;
    let bindings = spec
        .props
        .iter()
        .map(|(param, prop)| {
            let points = if off && info.bypass_by_value {
                let neutral = info.param(*param).map_or(0.0, |p| p.neutral);
                vec![(Ns::ZERO, neutral)]
            } else {
                points_for(e, *param, clip)
            };
            Binding { prop, points }
        })
        .collect();
    Planned {
        id: e.id,
        kind: e.kind(),
        active: !(off && !info.bypass_by_value),
        bin: spec.bin,
        bindings,
    }
}

/// The curve of `param` over `clip`, in clip time. Clip keys are already in
/// clip time; track keys are moved by the clip's start and cut to the clip.
fn points_for(e: &Effect, param: EffectParam, clip: &Clip) -> Vec<(Ns, f64)> {
    let Some(fixed) = e.params.static_value(param) else {
        return Vec::new();
    };
    let Some(keys) = e.keys_of(param) else {
        return vec![(Ns::ZERO, fixed)];
    };
    let keys = match e.owner {
        EffectOwner::Clip(_) => keys.to_vec(),
        EffectOwner::Track(_) => window_keys(keys, clip.timeline_start, Ns::ZERO, clip.duration),
    };
    keys.iter().map(|k| (k.at, k.value)).collect()
}

/// The GES side of one clip's effects: the elements and what they were last
/// given.
pub(crate) struct Built {
    structure: Structure,
    elements: Vec<ges::Effect>,
    /// Per effect, per binding: the points last written.
    written: Vec<Vec<Vec<(Ns, f64)>>>,
}

impl Built {
    pub fn structure(&self) -> &Structure {
        &self.structure
    }
}

/// Adds the planned effects to `gc` and binds their parameters. Must run
/// while the clip has not been committed yet (the same moment as the mix
/// binding) and with the GES lock held.
pub(crate) fn attach(gc: &ges::Clip, plan: &Plan) -> std::result::Result<Built, String> {
    let mut elements = Vec::with_capacity(plan.effects.len());
    for (index, e) in plan.effects.iter().enumerate() {
        let effect = ges::Effect::new(&e.bin)
            .map_err(|err| format!("effect {} ({}): {err}", e.id, e.bin))?;
        gc.add_top_effect(&effect, index as i32)
            .map_err(|err| format!("adding effect {}: {err}", e.id))?;
        effect.set_auto_clamp_control_sources(false);
        effect.set_active(e.active);
        for b in &e.bindings {
            let cs = gst_controller::InterpolationControlSource::new();
            cs.set_mode(gst_controller::InterpolationMode::Linear);
            for (t, v) in &b.points {
                let at = clock(*t).ok_or("negative effect time")?;
                if !cs.set(at, *v) {
                    return Err(format!("could not set a point of effect {}", e.id));
                }
            }
            if !effect.set_control_source(&cs, b.prop, "direct-absolute") {
                return Err(format!("could not bind {} of effect {}", b.prop, e.id));
            }
        }
        elements.push(effect);
    }
    Ok(Built {
        structure: plan.structure(),
        elements,
        written: plan
            .effects
            .iter()
            .map(|e| e.bindings.iter().map(|b| b.points.clone()).collect())
            .collect(),
    })
}

/// Rewrites the points of the bindings whose values changed. The structure
/// must be the same (the caller checked). Returns true if anything was
/// written.
pub(crate) fn rewrite(built: &mut Built, plan: &Plan) -> std::result::Result<bool, String> {
    let mut changed = false;
    for (i, e) in plan.effects.iter().enumerate() {
        for (j, b) in e.bindings.iter().enumerate() {
            if built.written[i][j] == b.points {
                continue;
            }
            let cs = built.elements[i]
                .control_binding(b.prop)
                .ok_or_else(|| format!("{} of effect {} is not bound", b.prop, e.id))?
                .property::<Option<gst::ControlSource>>("control-source")
                .and_then(|c| c.downcast::<gst_controller::TimedValueControlSource>().ok())
                .ok_or_else(|| format!("{} of effect {} has no control source", b.prop, e.id))?;
            write_points(&cs, &b.points)?;
            built.written[i][j] = b.points.clone();
            changed = true;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::effect::{GainParams, Key};
    use vodsmith_core::testutil::*;

    fn secs_key(t: i64, v: f64) -> Key {
        Key {
            at: secs(t),
            value: v,
        }
    }

    fn project() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, A1, secs(10), secs(10))]);
        p
    }

    fn add(p: &mut Project, owner: EffectOwner, gain: f64, keys: Vec<Key>) -> EffectId {
        run(
            p,
            EditCommand::AddEffect {
                owner,
                params: EffectParams::Gain(GainParams { gain }),
                index: None,
            },
        );
        let id = p.effects.last().unwrap().id;
        if !keys.is_empty() {
            run(
                p,
                EditCommand::SetEffectKeys {
                    id,
                    param: EffectParam::Gain,
                    keys,
                },
            );
        }
        id
    }

    #[test]
    fn a_gain_effect_plans_one_volume_bin_with_a_constant_point() {
        let mut p = project();
        add(
            &mut p,
            EffectOwner::Clip(vodsmith_core::model::ClipId(10)),
            0.5,
            vec![],
        );
        let plan = plan(&p, &p.clips[0]);
        assert_eq!(plan.effects.len(), 1);
        let e = &plan.effects[0];
        assert_eq!(e.bin, "volume");
        assert!(e.active);
        assert_eq!(e.bindings.len(), 1);
        assert_eq!(e.bindings[0].prop, "volume");
        assert_eq!(e.bindings[0].points, vec![(Ns::ZERO, 0.5)]);
    }

    #[test]
    fn keys_are_the_points_and_disabled_means_neutral() {
        let mut p = project();
        let id = add(
            &mut p,
            EffectOwner::Clip(vodsmith_core::model::ClipId(10)),
            1.0,
            vec![secs_key(0, 1.0), secs_key(5, 2.0)],
        );
        let c = p.clips[0].clone();
        let pl = plan(&p, &c);
        assert_eq!(
            pl.effects[0].bindings[0].points,
            vec![(secs(0), 1.0), (secs(5), 2.0)]
        );
        run(
            &mut p,
            EditCommand::EditEffect {
                id,
                enabled: Some(false),
                params: None,
            },
        );
        let off = plan(&p, &c);
        assert_eq!(off.effects[0].bindings[0].points, vec![(Ns::ZERO, 1.0)]);
        // Toggling does not change the element structure.
        assert_eq!(off.structure(), pl.structure());
    }

    #[test]
    fn track_effects_follow_the_clip_and_come_after_its_own() {
        let mut p = project();
        // Track gain keys in timeline time: 1 at 5 s, 3 at 25 s.
        let t = add(
            &mut p,
            EffectOwner::Track(A1),
            1.0,
            vec![secs_key(5, 1.0), secs_key(25, 3.0)],
        );
        let c = add(
            &mut p,
            EffectOwner::Clip(vodsmith_core::model::ClipId(10)),
            0.5,
            vec![],
        );
        let clip = p.clips[0].clone(); // 10 s .. 20 s
        let pl = plan(&p, &clip);
        let ids: Vec<EffectId> = pl.effects.iter().map(|e| e.id).collect();
        assert_eq!(ids, [c, t], "clip effects first, then the track's");
        let pts = &pl.effects[1].bindings[0].points;
        // At the clip's start (10 s) the curve is 1.5; at its end (20 s) 2.5.
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0].0, Ns::ZERO);
        assert!((pts[0].1 - 1.5).abs() < 1e-9);
        assert_eq!(pts[1].0, secs(10));
        assert!((pts[1].1 - 2.5).abs() < 1e-9);
    }

    #[test]
    fn a_colour_effect_plans_one_bin_with_a_point_per_parameter() {
        use vodsmith_core::colour::ColourParams;
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(10), secs(10))]);
        let owner = EffectOwner::Clip(vodsmith_core::model::ClipId(10));
        run(
            &mut p,
            EditCommand::AddEffect {
                owner,
                params: EffectParams::Colour(ColourParams {
                    saturation: 0.0,
                    ..ColourParams::NEUTRAL
                }),
                index: None,
            },
        );
        let id = p.effects[0].id;
        let pl = plan(&p, &p.clips[0]);
        let e = &pl.effects[0];
        assert_eq!(e.bin, "videobalance ! gamma");
        let props: Vec<&str> = e.bindings.iter().map(|b| b.prop).collect();
        assert_eq!(
            props,
            ["brightness", "contrast", "saturation", "hue", "gamma"]
        );
        assert_eq!(e.bindings[2].points, vec![(Ns::ZERO, 0.0)]);
        // Disabled: neutral by value, same structure.
        run(
            &mut p,
            EditCommand::EditEffect {
                id,
                enabled: Some(false),
                params: None,
            },
        );
        let off = plan(&p, &p.clips[0]);
        assert_eq!(off.effects[0].bindings[2].points, vec![(Ns::ZERO, 1.0)]);
        assert_eq!(off.structure(), pl.structure());
    }

    #[test]
    fn a_clip_without_effects_plans_nothing() {
        let p = project();
        assert!(plan(&p, &p.clips[0]).is_empty());
    }

    #[test]
    fn every_kind_has_a_spec_for_each_parameter() {
        for kind in EffectKind::ALL {
            let params = kind.default_params();
            let spec = spec_for(&params);
            assert!(!spec.bin.is_empty());
            // A censor's properties are derived from its box
            // (`censor::bindings`), tested there.
            if matches!(kind, EffectKind::Censor | EffectKind::Zoom) {
                continue;
            }
            for info in kind.info().params {
                assert!(
                    spec.props.iter().any(|(p, _)| *p == info.param),
                    "{} has no engine property for {}",
                    kind.name(),
                    info.param.name()
                );
            }
        }
    }
}
