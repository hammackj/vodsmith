//! Vertical shorts: the 9:16 reframe and burned-in
//! captions of a short's render, built into the GES timeline itself.
//!
//! The render is the main render of the short's range (same GES build, same
//! encode and AAC/loudness steps) with a 1080x1920 video track. Two things
//! differ, both done when the timeline is built ([`crate::timeline::build_short`]):
//!
//! # How the crop is animated
//! Every video clip is placed in the 1080x1920 frame by GES's own
//! compositor-pad properties (the `GstFramePositioner` of each source):
//! `width`/`height` scale the project-sized frame by `1080 / w` horizontally
//! and `1920 / H` vertically, where `w` is the crop window's width in source
//! pixels (`crop_window_width` in `vodsmith-core`), so the window is exactly
//! 1080 wide, and `posx` is `(offset - left) * scale`: the window slides by
//! moving the whole frame sideways under the fixed canvas. (`videocrop`'s
//! `left` and `right` would both have to move and round independently, which
//! changes the output width by a pixel and renegotiates the stream; a canvas
//! of constant size only ever sees a position.)
//!
//! `posx` carries one linear `InterpolationControlSource`
//! (`direct-absolute`) per clip, with a point at the clip's start and end
//! and at every crop key in between, so it equals `crop_at` (constant before
//! the first and after the last key). Control source times are the clip's
//! source time (the in-point plus the time into the clip), as for the mix
//! bindings. Each binding is created once, while the timeline is built and
//! before any pipeline plays, and is never replaced: GStreamer's
//! `gst_object_sync_values` walks an object's bindings without a lock (see
//! `timeline::attach_mix_binding`).
//!
//! # How captions are drawn
//! Each cue is a GES `TitleClip` (a transparent `videotestsrc` plus
//! `textoverlay`) on a layer above all others, for exactly the cue's time:
//! white text, black outline, centred and bottom aligned in the lower third
//! of the 1080x1920 frame. [`caption_cues`] lays the transcript out in lines.

use ges::glib;
use ges::prelude::*;
use gst_controller::prelude::*;
use vodsmith_core::captions::{Caption, word_groups};
use vodsmith_core::edit::{crop_at, crop_window_width, crop_x_bounds};
use vodsmith_core::model::{CaptionLayout, CaptionStyle, Clip, Short};
use vodsmith_core::time::{Ns, Range};

use crate::timeline::{clock, element_of};

/// The size of a short, in pixels.
pub const SHORT_SIZE: (u32, u32) = (1080, 1920);

/// Where the bottom of the caption text sits, as a fraction of the height
/// from the top (inside the lower third, above the player controls).
pub const CAPTION_BOTTOM: f64 = 0.84;

/// One caption on screen: times are relative to the short's start.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionCue {
    pub range: Range,
    /// Lines separated by `\n`.
    pub text: String,
}

/// How a render becomes a short (see the module docs).
#[derive(Clone, Debug)]
pub struct Reframe {
    /// The short: its crop keys (times relative to its start) place the
    /// window.
    pub short: Short,
    /// Burned-in captions, empty for none.
    pub captions: Vec<CaptionCue>,
    /// Font size in pixels of the 1080x1920 output.
    pub caption_size: u32,
}

/// Wraps `captions` (timeline captions, times relative to the short's start,
/// see `vodsmith_core::captions::build_captions`) into on-screen cues of at
/// most `style.max_lines` lines of at most `style.max_chars` characters (a
/// single longer word keeps its own line). A caption that needs several
/// pages is split in time in proportion to their characters.
///
/// In the `words` style the cues are instead word groups of 1 to 3
/// words, one cue per spoken word with that word coloured by Pango markup
/// (see [`word_cues`]).
pub fn caption_cues(captions: &[Caption], style: &CaptionStyle) -> Vec<CaptionCue> {
    if style.style == CaptionLayout::Words {
        return word_cues(captions, style);
    }
    let (max_chars, max_lines) = (usize::from(style.max_chars).max(1), style.max_lines.max(1));
    let mut cues = Vec::new();
    for c in captions {
        let mut lines: Vec<String> = Vec::new();
        for word in c.text.split_whitespace() {
            match lines.last_mut() {
                Some(l) if l.chars().count() + 1 + word.chars().count() <= max_chars => {
                    l.push(' ');
                    l.push_str(word);
                }
                _ => lines.push(word.to_string()),
            }
        }
        if lines.is_empty() {
            continue;
        }
        let pages: Vec<&[String]> = lines.chunks(usize::from(max_lines)).collect();
        let weight = |p: &[String]| p.iter().map(|l| l.chars().count()).sum::<usize>().max(1);
        let total: usize = pages.iter().map(|p| weight(p)).sum();
        let len = (c.range.end - c.range.start).0;
        let mut done = 0usize;
        for (i, page) in pages.iter().enumerate() {
            let start = c.range.start.0 + len * done as i64 / total as i64;
            done += weight(page);
            let end = if i + 1 == pages.len() {
                c.range.end.0
            } else {
                c.range.start.0 + len * done as i64 / total as i64
            };
            if end > start {
                cues.push(CaptionCue {
                    range: Range::new(Ns(start), Ns(end)),
                    text: page.join("\n"),
                });
            }
        }
    }
    cues
}

/// The colour of the spoken word in the `words` caption style (Pango
/// `foreground`).
pub const HIGHLIGHT_COLOR: &str = "#FFE600";

/// Word-style cues: the group's words on one line, the active word in
/// [`HIGHLIGHT_COLOR`]. Every cue of a group has the same words and font, so
/// the text does not move while the highlight steps along; only the markup
/// colour differs. `textoverlay` parses Pango markup, so words are escaped.
pub fn word_cues(captions: &[Caption], style: &CaptionStyle) -> Vec<CaptionCue> {
    word_groups(captions, usize::from(style.max_chars))
        .into_iter()
        .map(|c| {
            let text = c
                .words
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    let w = glib::markup_escape_text(w);
                    if i == c.active {
                        format!("<span foreground=\"{HIGHLIGHT_COLOR}\">{w}</span>")
                    } else {
                        w.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            CaptionCue {
                range: c.range,
                text,
            }
        })
        .collect()
}

impl Reframe {
    /// Window geometry for a project frame of `frame` pixels.
    fn geometry(&self, frame: (u32, u32)) -> Geometry {
        let win = f64::from(crop_window_width(frame.0, frame.1));
        Geometry {
            frame: (f64::from(frame.0), f64::from(frame.1)),
            win,
            sx: f64::from(SHORT_SIZE.0) / win,
            sy: f64::from(SHORT_SIZE.1) / f64::from(frame.1),
            bounds: crop_x_bounds(frame.0, frame.1),
        }
    }

    /// Left edge of the window in project-frame pixels at short time `t`
    /// (not rounded, clamped to the frame).
    fn left_at(&self, g: &Geometry, t: Ns) -> f64 {
        let x = crop_at(&self.short, t).clamp(g.bounds.0, g.bounds.1);
        (x * g.frame.0 - g.win / 2.0).clamp(0.0, (g.frame.0 - g.win).max(0.0))
    }

    /// Output-pixel `posx` of a frame whose left edge is `ox` pixels into
    /// the project frame, at short time `t`.
    fn posx_at(&self, g: &Geometry, ox: f64, t: Ns) -> f64 {
        (ox - self.left_at(g, t)) * g.sx
    }

    /// `(window width in project pixels, scale to the canvas horizontally,
    /// scale vertically)` for a project frame of `frame` pixels. A censor's
    /// bin reproduces the crop itself (see `censor`).
    pub(crate) fn window_scale(&self, frame: (u32, u32)) -> (f64, f64, f64) {
        let g = self.geometry(frame);
        (g.win, g.sx, g.sy)
    }

    /// The window's left edge in project-frame pixels at short time `t`.
    pub(crate) fn window_left(&self, frame: (u32, u32), t: Ns) -> f64 {
        self.left_at(&self.geometry(frame), t)
    }

    /// The short times (relative to its start) of the crop keys.
    pub(crate) fn crop_times(&self) -> Vec<Ns> {
        self.short.crop.iter().map(|k| k.at).collect()
    }

    /// The `(clip source time, posx)` control points for `clip`.
    pub(crate) fn posx_points(&self, frame: (u32, u32), ox: f64, clip: &Clip) -> Vec<(Ns, f64)> {
        let g = self.geometry(frame);
        let (t0, t1) = (clip.timeline_start, clip.timeline_end());
        let mut times = vec![t0];
        times.extend(
            self.short
                .crop
                .iter()
                .map(|k| k.at)
                .filter(|at| *at > t0 && *at < t1),
        );
        times.push(t1);
        times
            .into_iter()
            .map(|t| (clip.timeline_to_source(t), self.posx_at(&g, ox, t)))
            .collect()
    }

    /// Places `gc`, the GES clip of `clip` (a video or overlay recording of
    /// `native` pixels), in the short's frame and animates its position.
    pub(crate) fn position_clip(
        &self,
        gc: &ges::Clip,
        clip: &Clip,
        native: Option<(u32, u32)>,
        frame: (u32, u32),
    ) -> std::result::Result<(), String> {
        let g = self.geometry(frame);
        if g.win <= 0.0 {
            return Err("frame size".into());
        }
        // The recording fits inside the project frame (centred, aspect kept),
        // as GES scales it for a normal render.
        let (nw, nh) = native.map_or(g.frame, |(w, h)| (f64::from(w), f64::from(h)));
        let fit = (g.frame.0 / nw).min(g.frame.1 / nh);
        let (fw, fh) = (nw * fit, nh * fit);
        let (ox, oy) = ((g.frame.0 - fw) / 2.0, (g.frame.1 - fh) / 2.0);
        let te = element_of(gc, ges::TrackType::VIDEO).ok_or("no video element")?;
        let set = |name: &str, v: i32| {
            TimelineElementExtManual::set_child_property(&te, name, v.to_value())
                .map_err(|e| format!("setting {name}: {e}"))
        };
        set("width", (fw * g.sx).round() as i32)?;
        set("height", (fh * g.sy).round() as i32)?;
        set("posy", (oy * g.sy).round() as i32)?;
        let points = self.posx_points(frame, ox, clip);
        set("posx", points[0].1 as i32)?;
        te.set_auto_clamp_control_sources(false);
        let cs = gst_controller::InterpolationControlSource::new();
        cs.set_mode(gst_controller::InterpolationMode::Linear);
        for (at, v) in points {
            let at = clock(at).ok_or("negative crop time")?;
            if !cs.set(at, v) {
                return Err("could not set a crop point".into());
            }
        }
        // Once, while building; never replaced (module docs).
        if !te.set_control_source(&cs, "posx", "direct-absolute") {
            return Err("could not bind posx".into());
        }
        Ok(())
    }

    /// Adds one title clip per cue to `layer`.
    pub(crate) fn add_captions(
        &self,
        layer: &ges::Layer,
        family: &str,
    ) -> std::result::Result<(), String> {
        for cue in &self.captions {
            let (Some(start), Some(dur)) = (
                clock(cue.range.start),
                clock(cue.range.end - cue.range.start),
            ) else {
                return Err("negative caption time".into());
            };
            let tc = ges::TitleClip::new().ok_or("could not create a caption clip")?;
            tc.set_start(start);
            tc.set_duration(dur);
            layer
                .add_clip(&tc)
                .map_err(|e| format!("adding a caption: {e}"))?;
            let gc: ges::Clip = tc.upcast();
            self.style_caption(&gc, &cue.text, family)?;
        }
        Ok(())
    }

    fn style_caption(
        &self,
        gc: &ges::Clip,
        text: &str,
        family: &str,
    ) -> std::result::Result<(), String> {
        let find = |name: &str| {
            gc.lookup_child(name).map(|(_, p)| p).ok_or_else(|| {
                let names: Vec<String> = gc
                    .list_children_properties()
                    .iter()
                    .map(|p| p.name().to_string())
                    .collect();
                format!("caption has no child property {name} (has {names:?})")
            })
        };
        let set = |name: &str, v: glib::Value| {
            gc.set_child_property_by_pspec(find(name)?, v);
            Ok::<(), String>(())
        };
        let enum_value = |name: &str, value: i32| {
            glib::EnumClass::with_type(find(name)?.value_type())
                .and_then(|c| c.to_value(value))
                .ok_or_else(|| format!("{name}: no value {value}"))
        };
        set("text", text.to_value())?;
        set(
            "font-desc",
            caption_font(family, self.caption_size).to_value(),
        )?;
        // `textoverlay` enums by number (see `timeline::apply_title`):
        // halignment 1 = center; valignment 5 = absolute, where `y-absolute`
        // (0..1) is the top edge of the text box. The box is about 1.35
        // lines of the font size tall, so the bottom lands on
        // `CAPTION_BOTTOM` whatever the number of lines.
        let lines = text.lines().count().max(1) as f64;
        let box_h = lines * 1.35 * f64::from(self.caption_size) / f64::from(SHORT_SIZE.1);
        set("halignment", enum_value("halignment", 1)?)?;
        set("valignment", enum_value("valignment", 5)?)?;
        set("y-absolute", (CAPTION_BOTTOM - box_h).max(0.5).to_value())?;
        set("color", 0xFFFF_FFFFu32.to_value())?;
        // `draw-outline` is on by default in `textoverlay`.
        set("outline-color", 0xFF00_0000u32.to_value())?;
        set("draw-shadow", false.to_value())?;
        // The source is a solid `videotestsrc`: make it fully transparent.
        set("foreground-color", 0u32.to_value())?;
        Ok(())
    }
}

struct Geometry {
    frame: (f64, f64),
    win: f64,
    sx: f64,
    sy: f64,
    bounds: (f64, f64),
}

/// Pango description for captions of `size` output pixels. `textoverlay`
/// renders at 96 dpi scaled by `width / 640` (see `timeline::title_font_desc`).
fn caption_font(family: &str, size: u32) -> String {
    let pt = f64::from(size) / (4.0 / 3.0 * f64::from(SHORT_SIZE.0) / 640.0);
    format!("{family} Bold {:.1}", pt.max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::{Author, CropKey, ShortId};

    fn cap(a: i64, b: i64, text: &str) -> Caption {
        Caption {
            range: Range::new(Ns(a), Ns(b)),
            text: text.into(),
            words: Vec::new(),
        }
    }

    #[test]
    fn cues_wrap_to_the_style_and_split_in_time() {
        let style = CaptionStyle {
            max_lines: 2,
            max_chars: 10,
            size: 72,
            ..CaptionStyle::default()
        };
        // Lines: "one two" / "three four" / "five".
        let cues = caption_cues(&[cap(0, 1000, "one two three four five")], &style);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "one two\nthree four");
        assert_eq!(cues[1].text, "five");
        assert_eq!(cues[0].range.start, Ns(0));
        assert_eq!(cues[0].range.end, cues[1].range.start);
        assert_eq!(cues[1].range.end, Ns(1000));
    }

    #[test]
    fn a_long_word_keeps_its_own_line() {
        let style = CaptionStyle::default();
        let long = "x".repeat(40);
        let cues = caption_cues(&[cap(0, 10, &format!("hi {long} yo"))], &style);
        let lines: Vec<&str> = cues.iter().flat_map(|c| c.text.lines()).collect();
        assert_eq!(lines, vec!["hi", long.as_str(), "yo"]);
    }

    #[test]
    fn word_cues_colour_the_active_word_and_keep_the_text() {
        use vodsmith_core::captions::CaptionWord;
        let w = |a: i64, b: i64, t: &str| CaptionWord {
            range: Range::new(Ns(a), Ns(b)),
            text: t.into(),
        };
        let c = Caption {
            range: Range::new(Ns(0), Ns(300)),
            text: "a & b c".into(),
            words: vec![w(0, 100, "a"), w(100, 200, "&"), w(200, 300, "b")],
        };
        let style = CaptionStyle {
            style: CaptionLayout::Words,
            ..CaptionStyle::default()
        };
        let cues = caption_cues(&[c], &style);
        assert_eq!(cues.len(), 3);
        let hi = |t: &str| format!("<span foreground=\"{HIGHLIGHT_COLOR}\">{t}</span>");
        assert_eq!(cues[0].text, format!("{} &amp; b", hi("a")));
        assert_eq!(cues[1].text, format!("a {} b", hi("&amp;")));
        assert_eq!(cues[2].text, format!("a &amp; {}", hi("b")));
        // The visible text is identical in every cue of the group.
        assert_eq!(cues[0].range.end, cues[1].range.start);
    }

    fn short(keys: Vec<CropKey>) -> Short {
        Short {
            id: ShortId(1),
            name: "s".into(),
            range: Range::new(Ns(0), Ns(10)),
            crop: keys,
            captions: None,
            hide_titles: false,
            created_by: Author::User,
        }
    }

    #[test]
    fn posx_follows_crop_at_and_stays_in_the_canvas() {
        // 2560x1440: window 810, scale 1080/810.
        let r = Reframe {
            short: short(vec![
                CropKey { at: Ns(0), x: 0.0 }, // clamped to the left edge
                CropKey {
                    at: Ns(1_000),
                    x: 0.5,
                },
            ]),
            captions: Vec::new(),
            caption_size: 72,
        };
        let clip = Clip {
            id: vodsmith_core::model::ClipId(1),
            track: vodsmith_core::model::TrackId(1),
            asset: vodsmith_core::model::AssetId(1),
            stream_index: None,
            source_in: Ns(7_000),
            duration: Ns(2_000),
            timeline_start: Ns(0),
            gain: 1.0,
            fade_in: Ns::ZERO,
            fade_out: Ns::ZERO,
            link_group: None,
            label: None,
            content: vodsmith_core::model::ClipContent::Media,
            speed: Default::default(),
            speed_audio: Default::default(),
            jl: Default::default(),
        };
        let pts = r.posx_points((2560, 1440), 0.0, &clip);
        // Start, key at 1000, end: source times shifted by the in-point.
        assert_eq!(pts.len(), 3);
        assert_eq!(pts[0], (Ns(7_000), 0.0));
        let want = -((0.5 * 2560.0 - 405.0) * 1080.0 / 810.0);
        assert!((pts[1].1 - want).abs() < 1e-9 && pts[1].0 == Ns(8_000));
        assert!((pts[2].1 - want).abs() < 1e-9 && pts[2].0 == Ns(9_000));
    }
}
