//! Step 1 of the render: GES to H.264/HEVC + PCM in a `.mov`, with the
//! encoder picked by name and its properties set for the codec.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ges::glib;
use ges::prelude::*;
use vodsmith_core::model::Project;

use super::{
    MAX_CQ, MAX_CRF, RenderSettings, RenderStage, Shared, VideoCodec, bus_error, factories,
};
use crate::error::{EngineError, Result};
use crate::timeline::{self, MediaResolver, Mode, ns};

/// x264enc's largest `bitrate` (kbit/s): in a CRF render, no cap.
const CRF_MAX_KBPS: u32 = 2_048_000;

/// Element properties for `enc`: the bitrate and a keyframe every half second
/// (YouTube's recommendation). CPU encoders get a fast preset so a software
/// render stays usable. A CRF render gets x264's constant quality at the
/// `medium` preset instead of a bitrate.
fn encoder_properties(
    enc: &str,
    codec: VideoCodec,
    fps: u32,
) -> gst_pbutils::ElementPropertiesMapItem {
    let gop = (fps / 2).max(1);
    let bitrate_kbps = match codec {
        VideoCodec::H264 { bitrate_kbps } | VideoCodec::Hevc { bitrate_kbps } => bitrate_kbps,
        VideoCodec::H264Crf { crf } => {
            // x264enc keeps `bitrate` as the VBV maximum in quality mode
            // (default 2048 kbit/s): a 4K60 CRF 15 render came out capped
            // at ~2 Mbit/s, smeared and stuttering. Lift the cap to the
            // property's maximum so it is constant quality, as ffmpeg's
            // `-crf` (Kdenlive's render) is.
            let mut b = gst_pbutils::ElementPropertiesMapItem::builder(enc)
                .field("key-int-max", gop)
                .field("quantizer", u32::from(crf.min(MAX_CRF)))
                .field("bitrate", CRF_MAX_KBPS);
            for (prop, nick) in [("pass", "qual"), ("speed-preset", "medium")] {
                if let Some(v) = enum_nick(enc, prop, nick) {
                    b = b.field_value(prop, v);
                }
            }
            return b.build();
        }
        VideoCodec::HevcCq { cq, max_kbps } => {
            let mut b = gst_pbutils::ElementPropertiesMapItem::builder(enc)
                .field("gop-size", gop as i32)
                .field("const-quality", f64::from(cq.min(MAX_CQ)))
                // A target of 0 lets the quality decide; the cap only stops
                // a pathological scene from ballooning.
                .field("bitrate", 0u32)
                .field("max-bitrate", max_kbps)
                .field("spatial-aq", true)
                .field("temporal-aq", true)
                .field("rc-lookahead", 32u32)
                .field("bframes", 3u32)
                .field("b-adapt", true);
            for (prop, nick) in [
                ("preset", "p7"),
                ("tune", "high-quality"),
                ("rc-mode", "vbr"),
                ("multi-pass", "two-pass"),
            ] {
                if let Some(v) = enum_nick(enc, prop, nick) {
                    b = b.field_value(prop, v);
                }
            }
            return b.build();
        }
    };
    let b = gst_pbutils::ElementPropertiesMapItem::builder(enc).field("bitrate", bitrate_kbps);
    match enc {
        "nvh264enc" | "nvh265enc" => b.field("gop-size", gop as i32),
        "x264enc" | "x265enc" => {
            let b = b.field("key-int-max", gop);
            match enum_nick(enc, "speed-preset", "veryfast") {
                Some(v) => b.field_value("speed-preset", v),
                None => b,
            }
        }
        _ => b,
    }
    .build()
}

/// A `SendValue` of enum property `prop` of `factory` set to `nick`. The
/// encoding profile applies properties with `g_object_set_property`, which
/// does not convert strings to enums.
#[allow(unsafe_code)] // justified below
fn enum_nick(factory: &str, prop: &str, nick: &str) -> Option<glib::SendValue> {
    let el = gst::ElementFactory::make(factory).build().ok()?;
    let ty = el.find_property(prop)?.value_type();
    let value = glib::EnumClass::with_type(ty)?.to_value_by_nick(nick)?;
    // SAFETY: the value holds a plain enum (an integer), which is `Send`;
    // `try_into_send_value` cannot be used because the enum's type is only
    // known at run time.
    Some(unsafe { value.into_send_value() })
}

/// Step 1: GES to H.264/HEVC + PCM in a `.mov`. Returns the encoder that ran.
pub(super) fn encode(
    project: &Project,
    resolver: MediaResolver,
    settings: &RenderSettings,
    enc: &'static str,
    shared: &Shared,
    mov: &Path,
) -> Result<String> {
    // Declared first so it is released last, after the pipeline (and the
    // encoder session in it) is back to Null. Software encoders need none.
    let _gpu = if enc.starts_with("nv") {
        shared.set_stage(RenderStage::WaitingForGpu);
        let permit = vodsmith_core::gpu::nvenc()
            .acquire(vodsmith_core::gpu::Holder::Export, &|| {
                shared.cancel.load(Ordering::Relaxed)
            })
            .map_err(|_| EngineError::Cancelled)?;
        shared.set_stage(RenderStage::Preparing);
        Some(permit)
    } else {
        None
    };
    let gt = match &settings.reframe {
        Some(reframe) => timeline::build_short(project, resolver, reframe)?,
        None => timeline::build_sized(
            project,
            resolver,
            Mode::Render,
            (settings.width, settings.height),
        )?,
    };
    let pipeline = ges::Pipeline::new();
    pipeline.set_timeline(&gt.timeline)?;

    let container = encoding_profile(settings, enc, project.settings.fps.nominal_fps());

    // GES still builds its preview playsink in render mode; with the default
    // sinks a large frame can fail to negotiate and stall the muxer. Give the
    // preview branch sinks that accept anything.
    let fake = |name: &str| {
        gst::ElementFactory::make("fakesink")
            .name(name)
            .property("sync", false)
            .build()
    };
    pipeline.preview_set_video_sink(Some(&fake("preview-video-null")?));
    pipeline.preview_set_audio_sink(Some(&fake("preview-audio-null")?));
    let uri = glib::filename_to_uri(mov, None)
        .map_err(|e| EngineError::Render(format!("output path: {e}")))?;
    pipeline.set_render_settings(&uri, &container)?;
    pipeline.set_mode(ges::PipelineFlags::RENDER)?;
    let updating = crate::player::track_updates(&pipeline);

    shared.set_stage(RenderStage::Encoding);
    let result = run_to_eos(&pipeline, enc, shared);
    // As the player does (see its module docs): going to NULL while a
    // composition is still in a stack update (preroll, or the one at EOS)
    // can crash GES's task thread, so let it settle first, bounded.
    if !crate::player::settle_for_teardown(
        pipeline.upcast_ref(),
        &updating,
        crate::player::UNLOAD_SETTLE,
    ) {
        tracing::warn!("render pipeline did not settle; tearing it down anyway");
    }
    let _ = pipeline.set_state(gst::State::Null);
    result
}

/// The `.mov` encoding profile: H.264 (high) or HEVC by the encoder `enc`
/// with its properties for `fps`, and raw PCM audio.
fn encoding_profile(
    settings: &RenderSettings,
    enc: &'static str,
    fps: u32,
) -> gst_pbutils::EncodingContainerProfile {
    let video_caps = match settings.video {
        VideoCodec::H264 { .. } | VideoCodec::H264Crf { .. } => gst::Caps::builder("video/x-h264")
            .field("profile", "high")
            .build(),
        VideoCodec::Hevc { .. } | VideoCodec::HevcCq { .. } => {
            gst::Caps::builder("video/x-h265").build()
        }
    };
    let video = gst_pbutils::EncodingVideoProfile::builder(&video_caps)
        .presence(1)
        // The factory name selects the encoder.
        .preset_name(enc)
        .element_properties(
            gst_pbutils::ElementProperties::builder_map()
                .item(encoder_properties(enc, settings.video, fps))
                .build(),
        )
        .build();
    // Raw PCM: AAC is encoded by ffmpeg afterwards (decision 0003, bug 3).
    let audio = gst_pbutils::EncodingAudioProfile::builder(
        &gst::Caps::builder("audio/x-raw")
            .field("format", "S24LE")
            .build(),
    )
    .presence(1)
    .build();
    gst_pbutils::EncodingContainerProfile::builder(&gst::Caps::builder("video/quicktime").build())
        .name("vodsmith-render")
        .add_profile(video)
        .add_profile(audio)
        .build()
}

/// Plays `pipeline` to the end, reporting the position and watching for
/// cancel; returns the encoder once it is seen in the pipeline.
fn run_to_eos(pipeline: &ges::Pipeline, enc: &'static str, shared: &Shared) -> Result<String> {
    let bus = pipeline.bus().expect("pipeline has a bus");
    pipeline.set_state(gst::State::Playing)?;
    let mut encoder: Option<String> = None;
    // Poll on the first pass. (`checked_sub`: an `Instant` cannot go
    // before the clock's origin, which can be boot time.)
    let mut last_poll = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    loop {
        if shared.cancel.load(Ordering::Relaxed) {
            return Err(EngineError::Cancelled);
        }
        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(100)) {
            match msg.view() {
                gst::MessageView::Eos(_) => break,
                gst::MessageView::Error(e) => return Err(bus_error(&msg, e)),
                _ => {}
            }
        }
        if last_poll.elapsed() >= Duration::from_millis(100) {
            last_poll = Instant::now();
            if let Some(pos) = pipeline.query_position::<gst::ClockTime>() {
                shared
                    .position
                    .store(ns(pos).0.min(shared.duration), Ordering::Relaxed);
            }
            // Encoders are plugged when the first buffers arrive; look
            // until found, then keep the answer.
            if encoder.is_none() {
                let names = factories(pipeline.upcast_ref());
                if names.iter().any(|n| n == enc) {
                    encoder = Some(enc.to_string());
                }
            }
        }
    }
    let names = factories(pipeline.upcast_ref());
    if encoder.is_some() || names.iter().any(|n| n == enc) {
        tracing::info!(encoder = enc, "render video encoder");
        return Ok(enc.to_string());
    }
    let others: Vec<&String> = names.iter().filter(|n| n.ends_with("enc")).collect();
    Err(EngineError::Render(format!(
        "`{enc}` did not run (encoders in the pipeline: {others:?})"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A CQ render is NVENC's constant quality at its best settings.
    #[test]
    fn a_cq_render_uses_nvenc_quality_settings() {
        crate::init().unwrap();
        let p = encoder_properties(
            "nvh265enc",
            VideoCodec::HevcCq {
                cq: 17,
                max_kbps: 200_000,
            },
            60,
        );
        assert_eq!(p.get::<f64>("const-quality").unwrap(), 17.0);
        assert_eq!(p.get::<u32>("max-bitrate").unwrap(), 200_000);
        assert_eq!(p.get::<u32>("bitrate").unwrap(), 0);
        assert!(p.get::<bool>("temporal-aq").unwrap());
        assert_eq!(p.get::<i32>("gop-size").unwrap(), 30);
        if gst::ElementFactory::find("nvh265enc").is_some() {
            for prop in ["preset", "tune", "rc-mode", "multi-pass"] {
                assert!(p.has_field(prop), "{prop}");
            }
        }
    }

    /// A CRF render is constant quality: x264enc's bitrate (its VBV cap
    /// in quality mode) is lifted, not left at the 2048 kbit/s default.
    #[test]
    fn a_crf_render_has_no_bitrate_cap() {
        crate::init().unwrap();
        let p = encoder_properties("x264enc", VideoCodec::H264Crf { crf: 15 }, 60);
        assert_eq!(p.get::<u32>("bitrate").unwrap(), CRF_MAX_KBPS);
        assert_eq!(p.get::<u32>("quantizer").unwrap(), 15);
    }
}
