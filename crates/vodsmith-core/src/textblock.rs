//! Styled text blocks: lines of text, each in one of
//! the block's styles, stacked top to bottom with explicit spacing and
//! centred horizontally. The outro's thank-you text and its credit roll are
//! text blocks; `vodsmith_media::textblock` draws them.
//!
//! Every length is in pixels at the reference height (1080,
//! [`REFERENCE_HEIGHT`]) and scales with the output height, so a design
//! made for 1080p keeps its layout at 4K.

use serde::{Deserialize, Serialize};

pub use crate::thumblayout::{REFERENCE_HEIGHT, Rgba, Shadow};

/// Where a style's font comes from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontSource {
    /// An installed font, found by family name (fontconfig).
    Family(String),
    /// A font file.
    File(String),
}

/// How one line of a block looks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    pub font: FontSource,
    /// CSS / OpenType weight: 400 regular, 700 bold. A variable font is set
    /// to it on its `wght` axis.
    pub weight: u16,
    /// Font size.
    pub size: f64,
    pub colour: Rgba,
    /// Space added after every character, the outro's letter-spacing (Qt
    /// adds it after the last character too, so a centred line includes it).
    #[serde(default)]
    pub tracking: f64,
    /// Width and colour of the outline: a pen centred on the glyph edge, so
    /// it reaches half its width outside the glyph (as in Kdenlive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline: Option<(f64, Rgba)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Shadow>,
}

/// One line of a block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextLine {
    pub text: String,
    /// Index into [`TextBlock::styles`].
    pub style: usize,
    /// Extra space above the line.
    #[serde(default)]
    pub before: f64,
    /// From the top of this line to the top of the next one.
    pub advance: f64,
}

/// A stack of styled lines, each centred on the block's width.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    pub styles: Vec<TextStyle>,
    pub lines: Vec<TextLine>,
    /// Space below the last line.
    #[serde(default)]
    pub bottom: f64,
}

impl TextBlock {
    /// Top of each line, at the reference height.
    pub fn line_tops(&self) -> Vec<f64> {
        let mut y = 0.0;
        self.lines
            .iter()
            .map(|l| {
                y += l.before;
                let top = y;
                y += l.advance;
                top
            })
            .collect()
    }

    /// The block's height at the reference height.
    pub fn height(&self) -> f64 {
        self.lines.iter().map(|l| l.before + l.advance).sum::<f64>() + self.bottom
    }

    /// Why the block cannot be drawn: a line naming a style it does not
    /// have, or a size that is not positive.
    pub fn check(&self) -> Result<(), String> {
        for (i, l) in self.lines.iter().enumerate() {
            if l.style >= self.styles.len() {
                return Err(format!(
                    "line {} uses style {} of {}",
                    i + 1,
                    l.style,
                    self.styles.len()
                ));
            }
        }
        if let Some(s) = self
            .styles
            .iter()
            .find(|s| s.size.is_nan() || s.size <= 0.0)
        {
            return Err(format!("a style has size {}", s.size));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(size: f64) -> TextStyle {
        TextStyle {
            font: FontSource::Family("Inter".into()),
            weight: 400,
            size,
            colour: [255, 255, 255, 255],
            tracking: 0.0,
            outline: None,
            shadow: None,
        }
    }

    #[test]
    fn tops_and_height_follow_before_and_advance() {
        let b = TextBlock {
            styles: vec![style(42.0)],
            lines: vec![
                TextLine {
                    text: "HEAD".into(),
                    style: 0,
                    before: 0.0,
                    advance: 42.0 * 1.3 + 70.0,
                },
                TextLine {
                    text: "TIER".into(),
                    style: 0,
                    before: 0.0,
                    advance: 34.0 * 1.3 + 34.0,
                },
                TextLine {
                    text: "TIER 2".into(),
                    style: 0,
                    before: 56.0,
                    advance: 66.0,
                },
            ],
            bottom: 30.0,
        };
        let tops = b.line_tops();
        assert!((tops[1] - 124.6).abs() < 1e-9);
        assert!((tops[2] - (124.6 + 78.2 + 56.0)).abs() < 1e-9);
        assert!((b.height() - (124.6 + 78.2 + 56.0 + 66.0 + 30.0)).abs() < 1e-9);
        assert!(b.check().is_ok());
    }

    #[test]
    fn check_refuses_a_missing_style_and_a_zero_size() {
        let mut b = TextBlock {
            styles: vec![style(10.0)],
            lines: vec![TextLine {
                text: "x".into(),
                style: 1,
                before: 0.0,
                advance: 10.0,
            }],
            bottom: 0.0,
        };
        assert!(b.check().is_err());
        b.lines[0].style = 0;
        b.styles[0].size = 0.0;
        assert!(b.check().is_err());
    }

    #[test]
    fn round_trips_through_json() {
        let b = TextBlock {
            styles: vec![TextStyle {
                outline: Some((2.0, [0, 0, 0, 190])),
                shadow: Some(Shadow {
                    offset: (3.0, 4.0),
                    blur: 14.0,
                    colour: [0, 0, 0, 0xc8],
                }),
                ..style(44.0)
            }],
            lines: vec![],
            bottom: 0.0,
        };
        let json = serde_json::to_string(&b).unwrap();
        assert_eq!(serde_json::from_str::<TextBlock>(&json).unwrap(), b);
    }
}

/// The band of the screen a credit roll is seen through, at the reference
/// height: the roll shows between `top` and `bottom` and fades
/// linearly over `fade` at both edges.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RollWindow {
    pub top: f64,
    pub bottom: f64,
    pub fade: f64,
}

impl Default for RollWindow {
    /// The outro's band: 40–650 with 110 px ramps.
    fn default() -> RollWindow {
        RollWindow {
            top: 40.0,
            bottom: 650.0,
            fade: 110.0,
        }
    }
}

/// A name shorter on screen than this is hard to read on a phone
/// (past about 80 names, lengthen the roll instead).
pub const MIN_NAME_SECS: f64 = 4.0;

/// A credit roll: a tall text block that scrolls straight up,
/// linearly, through a window, over `frames` frames. Its top is at the
/// window's bottom on the first frame and its bottom at the window's top on
/// the last, so the speed follows from the height and the length.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Roll {
    pub block: TextBlock,
    pub window: RollWindow,
    /// The frames the scroll is drawn for (the clip's length when drawn).
    pub frames: u32,
}

/// How fast a roll moves and how long a name stays readable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RollStats {
    /// The block's height, reference pixels.
    pub height: f64,
    /// How far it travels, reference pixels.
    pub travel: f64,
    /// Reference pixels per second.
    pub speed: f64,
    /// Seconds a line takes to cross the window.
    pub name_secs: f64,
}

impl Roll {
    /// The scroll offset at frame `f`, reference pixels: a line at block
    /// height `y` is on screen at `y - viewport(f)`.
    pub fn viewport(&self, f: u32) -> f64 {
        let start = -self.window.bottom;
        let end = self.block.height() - self.window.top;
        if self.frames <= 1 {
            return start;
        }
        start + (end - start) * f64::from(f.min(self.frames - 1)) / f64::from(self.frames - 1)
    }

    pub fn stats(&self, fps: crate::time::FrameRate) -> RollStats {
        let height = self.block.height();
        let travel = height - self.window.top + self.window.bottom;
        let secs = f64::from(self.frames) * f64::from(fps.den) / f64::from(fps.num.max(1));
        let speed = if secs > 0.0 { travel / secs } else { 0.0 };
        let name_secs = if speed > 0.0 {
            (self.window.bottom - self.window.top) / speed
        } else {
            f64::INFINITY
        };
        RollStats {
            height,
            travel,
            speed,
            name_secs,
        }
    }

    /// Why the roll cannot be drawn.
    pub fn check(&self) -> Result<(), String> {
        self.block.check()?;
        let w = &self.window;
        if !(w.top.is_finite() && w.bottom.is_finite() && w.fade.is_finite()) {
            return Err("the window must be finite".into());
        }
        if w.bottom <= w.top {
            return Err("the window's bottom must be below its top".into());
        }
        if w.fade < 0.0 || 2.0 * w.fade > w.bottom - w.top {
            return Err("the window's fades must fit inside it".into());
        }
        if self.frames < 2 {
            return Err("a roll needs at least two frames".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod roll_tests {
    use super::*;
    use crate::time::FrameRate;

    /// A block `h` reference pixels tall.
    fn block(h: f64) -> TextBlock {
        TextBlock {
            styles: vec![TextStyle {
                font: FontSource::Family("TikTok Sans".into()),
                weight: 400,
                size: 44.0,
                colour: [255; 4],
                tracking: 0.0,
                outline: None,
                shadow: None,
            }],
            lines: vec![TextLine {
                text: "x".into(),
                style: 0,
                before: 0.0,
                advance: h,
            }],
            bottom: 0.0,
        }
    }

    #[test]
    fn the_roll_enters_at_the_window_bottom_and_leaves_at_its_top() {
        let r = Roll {
            block: block(1000.0),
            window: RollWindow::default(),
            frames: 1800,
        };
        // Frame 0: the block's top (y = 0) is at the window's bottom.
        assert_eq!(0.0 - r.viewport(0), 650.0);
        // Last frame: its bottom (y = 1000) is at the window's top.
        assert!((1000.0 - r.viewport(1799) - 40.0).abs() < 1e-9);
        // Linear: the middle frame is half way.
        let mid = (r.viewport(0) + r.viewport(1799)) / 2.0;
        assert!(
            (r.viewport(1799) - r.viewport(1798) - (r.viewport(1) - r.viewport(0))).abs() < 1e-9
        );
        assert!((r.viewport(899) + r.viewport(900)) / 2.0 - mid < 1e-9);
    }

    /// October 2026: a 5221 px roll at 4K travels 6441 px in 30 s at 60 fps,
    /// about 215 px/s (4K pixels), and each name is on screen ~5.7 s.
    #[test]
    fn the_october_numbers() {
        let r = Roll {
            block: block(5221.0 / 2.0),
            window: RollWindow::default(),
            frames: 1800,
        };
        let s = r.stats(FrameRate::new(60, 1));
        assert!((s.travel * 2.0 - 6441.0).abs() < 1e-6, "{}", s.travel * 2.0);
        assert!((s.speed * 2.0 - 214.7).abs() < 0.05, "{}", s.speed * 2.0);
        assert!((s.name_secs - 5.68).abs() < 0.01, "{}", s.name_secs);
        assert!(s.name_secs >= MIN_NAME_SECS);
        assert!(r.check().is_ok());
    }

    #[test]
    fn check_refuses_bad_windows_and_lengths() {
        let ok = Roll {
            block: block(100.0),
            window: RollWindow::default(),
            frames: 60,
        };
        let bad = |f: fn(&mut Roll)| {
            let mut r = ok.clone();
            f(&mut r);
            r.check().is_err()
        };
        assert!(bad(|r| r.window.bottom = r.window.top));
        assert!(bad(|r| r.window.fade = 400.0));
        assert!(bad(|r| r.frames = 1));
        assert!(ok.check().is_ok());
    }
}
