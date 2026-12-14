//! First-frame thumbnails for the media panel, decoded from the
//! proxy video.

use std::path::Path;

use gst::prelude::*;

use crate::error::{MediaError, Result};

/// Straight RGBA8 pixels, `width * height * 4` bytes.
#[derive(Debug, Clone)]
pub struct Thumbnail {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Decodes the first frame of `video` scaled to `width` x `height`.
pub fn first_frame(video: &Path, width: u32, height: u32) -> Result<Thumbnail> {
    crate::init()?;
    let location = video
        .to_str()
        .ok_or_else(|| MediaError::Invalid(format!("non-UTF-8 path {}", video.display())))?;
    let desc = format!(
        "filesrc name=src ! decodebin ! videoconvertscale ! \
         video/x-raw,format=RGBA,width={width},height={height} ! \
         appsink name=sink sync=false max-buffers=1"
    );
    let pipeline = gst::parse::launch(&desc)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| MediaError::Gst("thumbnail pipeline is not a pipeline".into()))?;
    let missing = || MediaError::Gst("thumbnail pipeline element missing".into());
    pipeline
        .by_name("src")
        .ok_or_else(missing)?
        .set_property("location", location);
    let sink = pipeline
        .by_name("sink")
        .ok_or_else(missing)?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| missing())?;

    let result = pull_first(&pipeline, &sink, width as usize, height as usize);
    let _ = pipeline.set_state(gst::State::Null);
    result
}

fn pull_first(
    pipeline: &gst::Pipeline,
    sink: &gst_app::AppSink,
    width: usize,
    height: usize,
) -> Result<Thumbnail> {
    pipeline.set_state(gst::State::Paused)?;
    let bus = pipeline
        .bus()
        .ok_or_else(|| MediaError::Gst("pipeline has no bus".into()))?;
    let msg = bus.timed_pop_filtered(
        gst::ClockTime::from_seconds(10),
        &[gst::MessageType::AsyncDone, gst::MessageType::Error],
    );
    match msg.as_ref().map(|m| m.view()) {
        Some(gst::MessageView::AsyncDone(_)) => {}
        Some(gst::MessageView::Error(e)) => return Err(MediaError::Gst(e.error().to_string())),
        _ => return Err(MediaError::Gst("timed out decoding the first frame".into())),
    }
    let sample = sink
        .try_pull_preroll(gst::ClockTime::from_seconds(2))
        .ok_or_else(|| MediaError::Gst("no first frame".into()))?;
    let buffer = sample
        .buffer()
        .ok_or_else(|| MediaError::Gst("first frame has no buffer".into()))?;
    let map = buffer
        .map_readable()
        .map_err(|e| MediaError::Gst(e.to_string()))?;
    let rgba = map.as_slice().to_vec();
    if rgba.len() != width * height * 4 {
        return Err(MediaError::Invalid(format!(
            "thumbnail is {} bytes, expected {}",
            rgba.len(),
            width * height * 4
        )));
    }
    Ok(Thumbnail {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_first_frame_of_a_fixture() {
        let dir = crate::require_fixtures!();
        let t = first_frame(&dir.join("a.mov"), 96, 54).unwrap();
        assert_eq!((t.width, t.height), (96, 54));
        assert_eq!(t.rgba.len(), 96 * 54 * 4);
        assert!(t.rgba.iter().any(|b| *b != 0));
    }

    #[test]
    fn missing_file_is_an_error() {
        assert!(first_frame(Path::new("/nonexistent/video.mov"), 32, 18).is_err());
    }
}
