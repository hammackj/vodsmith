//! The series thumbnail template: slots on a canvas, the
//! four presets and the layout maths. Pure data: no image or font code lives
//! here, the renderer is `vodsmith-media::thumbrender`.
//!
//! All positions are fractions of the canvas (x of its width, y of its
//! height), so a layout keeps its look at 1920x1080 and 1280x720.

use serde::{Deserialize, Serialize};

use crate::series::{Series, expand_title_pattern};

/// Straight (non-premultiplied) RGBA.
pub type Rgba = [u8; 4];

/// The reference canvas height that text sizes and outline widths are
/// written for.
pub const REFERENCE_HEIGHT: f64 = 1080.0;
/// Line height as a multiple of the text size.
pub const LINE_HEIGHT: f64 = 1.2;

/// A file a slot draws with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetRef {
    /// The series logo (`Series::series_logo`).
    SeriesLogo,
    /// The game logo (`Series::game_logo`).
    GameLogo,
    /// A file in `assets/images/`.
    Image(String),
    /// A file in `assets/fonts/`.
    Font(String),
}

impl AssetRef {
    /// Series-relative path of the file, `None` when a logo is not set.
    pub fn relative_path(&self, series: &Series) -> Option<String> {
        match self {
            AssetRef::SeriesLogo => series.series_logo.clone(),
            AssetRef::GameLogo => series.game_logo.clone(),
            AssetRef::Image(n) => Some(format!("assets/images/{n}")),
            AssetRef::Font(n) => Some(format!("assets/fonts/{n}")),
        }
    }
}

/// One of nine points of a rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl Anchor {
    pub const ALL: [Anchor; 9] = [
        Anchor::TopLeft,
        Anchor::TopCenter,
        Anchor::TopRight,
        Anchor::CenterLeft,
        Anchor::Center,
        Anchor::CenterRight,
        Anchor::BottomLeft,
        Anchor::BottomCenter,
        Anchor::BottomRight,
    ];

    /// The point as fractions of a rectangle: (0, 0) top-left, (1, 1)
    /// bottom-right.
    pub fn fraction(self) -> (f64, f64) {
        let col = match self {
            Anchor::TopLeft | Anchor::CenterLeft | Anchor::BottomLeft => 0.0,
            Anchor::TopCenter | Anchor::Center | Anchor::BottomCenter => 0.5,
            _ => 1.0,
        };
        let row = match self {
            Anchor::TopLeft | Anchor::TopCenter | Anchor::TopRight => 0.0,
            Anchor::CenterLeft | Anchor::Center | Anchor::CenterRight => 0.5,
            _ => 1.0,
        };
        (col, row)
    }
}

/// Horizontal text alignment inside the slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    Left,
    #[default]
    Center,
    Right,
}

/// A drop shadow: a blurred, offset copy of the text.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shadow {
    /// Pixels at the reference height.
    pub offset: (f64, f64),
    /// Blur radius, pixels at the reference height.
    pub blur: f64,
    pub colour: Rgba,
}

/// A text slot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextSlot {
    /// Title-pattern placeholders, see `series::TITLE_PLACEHOLDERS`.
    pub pattern: String,
    pub font: AssetRef,
    /// Pixels at the reference height (1080), scaled with the canvas.
    pub size: f64,
    pub fill: Rgba,
    /// Outline width (reference-height pixels) and colour.
    pub outline: (f64, Rgba),
    pub shadow: Option<Shadow>,
    pub uppercase: bool,
    pub max_lines: u32,
    pub align: Align,
}

impl TextSlot {
    /// The text this slot shows for the episode (placeholders expanded,
    /// upper-cased when asked).
    pub fn expand(&self, series: &Series, values: &EpisodeValues) -> String {
        let t = expand_title_pattern(
            &self.pattern,
            &series.name,
            series.game.as_deref(),
            values.episode,
            values.title.as_deref(),
        );
        if self.uppercase { t.to_uppercase() } else { t }
    }
}

/// What a slot draws.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotKind {
    /// The episode's chosen frame, scaled to cover the slot.
    Frame,
    Image(AssetRef),
    Text(TextSlot),
    /// A flat block behind text.
    Panel {
        colour: Rgba,
        opacity: f64,
        /// Corner radius, pixels at the reference height.
        radius: f64,
    },
}

/// One element of the layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub id: String,
    pub kind: SlotKind,
    pub anchor: Anchor,
    /// Fractions of the canvas width and height.
    pub offset: (f64, f64),
    /// Fraction of the canvas width.
    pub width: f64,
    /// Fraction of the canvas height. `None`: a panel or frame fills the
    /// canvas height, an image follows its aspect, text follows its size
    /// and `max_lines`.
    #[serde(default)]
    pub height: Option<f64>,
    pub z: i32,
    pub visible: bool,
}

/// A rectangle in canvas units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// Pixel rectangle `(x, y, w, h)`: edges are rounded, so neighbours
    /// share an edge and a rectangle touching the canvas edge ends on it.
    pub fn to_px(self) -> (i64, i64, u32, u32) {
        let x0 = self.x.round();
        let y0 = self.y.round();
        let x1 = (self.x + self.w).round();
        let y1 = (self.y + self.h).round();
        (
            x0 as i64,
            y0 as i64,
            (x1 - x0).max(0.0) as u32,
            (y1 - y0).max(0.0) as u32,
        )
    }
}

impl Slot {
    /// The slot's rectangle on a `canvas` (width, height) in pixels.
    /// `aspect` (width / height) of the picture, for an image slot without
    /// an explicit height.
    pub fn rect(&self, canvas: (u32, u32), aspect: Option<f64>) -> Rect {
        let (cw, ch) = (canvas.0 as f64, canvas.1 as f64);
        let w = self.width * cw;
        let h = match (self.height, &self.kind) {
            (Some(h), _) => h * ch,
            (None, SlotKind::Image(_)) => match aspect {
                Some(a) if a > 0.0 => w / a,
                _ => w,
            },
            (None, SlotKind::Text(t)) => {
                t.size * LINE_HEIGHT * f64::from(t.max_lines.max(1)) * ch / REFERENCE_HEIGHT
            }
            (None, _) => ch,
        };
        let (ax, ay) = self.anchor.fraction();
        Rect {
            x: ax * cw + self.offset.0 * cw - ax * w,
            y: ay * ch + self.offset.1 * ch - ay * h,
            w,
            h,
        }
    }
}

/// Values the text slots expand with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeValues {
    pub episode: Option<u32>,
    /// The episode title (`{ep_title}`), or the thumbnail override.
    pub title: Option<String>,
}

/// Where the frame sits inside its slot: scaled to cover, then `zoom`, then
/// moved by `pan`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FramePlacement {
    /// 1.0 = just covers the slot.
    pub zoom: f64,
    /// -1..1 of the available overflow on each axis; 0 = centred.
    pub pan: (f64, f64),
}

impl Default for FramePlacement {
    fn default() -> Self {
        FramePlacement {
            zoom: 1.0,
            pan: (0.0, 0.0),
        }
    }
}

/// The four starting points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    CornerBadge,
    BigTitle,
    Split,
    Clean,
    TitleGame,
}

impl Preset {
    pub const ALL: [Preset; 5] = [
        Preset::CornerBadge,
        Preset::BigTitle,
        Preset::Split,
        Preset::Clean,
        Preset::TitleGame,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Preset::CornerBadge => "Corner badge",
            Preset::BigTitle => "Big title",
            Preset::Split => "Split",
            Preset::Clean => "Clean",
            Preset::TitleGame => "Title & game",
        }
    }

    /// The layout at 1920x1080 with text drawn in `font`.
    pub fn build(self, font: AssetRef) -> ThumbLayout {
        match self {
            Preset::CornerBadge => ThumbLayout::corner_badge(font),
            Preset::BigTitle => ThumbLayout::big_title(font),
            Preset::Split => ThumbLayout::split(font),
            Preset::Clean => ThumbLayout::clean(font),
            Preset::TitleGame => ThumbLayout::title_game(font),
        }
    }
}

/// The series' thumbnail template.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThumbLayout {
    /// Design size in pixels; 1920x1080 or 1280x720.
    pub size: (u32, u32),
    pub slots: Vec<Slot>,
    pub background: Rgba,
}

const WHITE: Rgba = [255, 255, 255, 255];
const BLACK: Rgba = [0, 0, 0, 255];

fn slot(id: &str, kind: SlotKind, anchor: Anchor, offset: (f64, f64), width: f64, z: i32) -> Slot {
    Slot {
        id: id.to_string(),
        kind,
        anchor,
        offset,
        width,
        height: None,
        z,
        visible: true,
    }
}

fn text(pattern: &str, font: &AssetRef, size: f64, max_lines: u32, align: Align) -> SlotKind {
    SlotKind::Text(TextSlot {
        pattern: pattern.to_string(),
        font: font.clone(),
        size,
        fill: WHITE,
        outline: (size / 22.0, BLACK),
        shadow: Some(Shadow {
            offset: (size / 40.0, size / 40.0),
            blur: size / 30.0,
            colour: [0, 0, 0, 170],
        }),
        uppercase: false,
        max_lines,
        align,
    })
}

/// Text with the episode number's look: the outline in proportion to the
/// size, the drop shadow of the 300 px number whatever the size.
fn number_styled(pattern: &str, font: &AssetRef, size: f64, align: Align) -> SlotKind {
    let mut kind = text(pattern, font, size, 1, align);
    if let (SlotKind::Text(t), SlotKind::Text(n)) = (&mut kind, text("", font, 300.0, 1, align)) {
        t.shadow = n.shadow;
    }
    kind
}

fn frame_full() -> Slot {
    slot("frame", SlotKind::Frame, Anchor::Center, (0.0, 0.0), 1.0, 0)
}

fn logo(id: &str, which: AssetRef, anchor: Anchor, offset: (f64, f64), width: f64, z: i32) -> Slot {
    slot(id, SlotKind::Image(which), anchor, offset, width, z)
}

impl ThumbLayout {
    fn new(slots: Vec<Slot>) -> Self {
        ThumbLayout {
            size: (1920, 1080),
            slots,
            background: [16, 16, 20, 255],
        }
    }

    /// The built-in look: frame, series logo top-left, small game logo
    /// bottom-left, a big outlined episode number top-right.
    pub fn corner_badge(font: AssetRef) -> Self {
        ThumbLayout::new(vec![
            frame_full(),
            logo(
                "series_logo",
                AssetRef::SeriesLogo,
                Anchor::TopLeft,
                (0.02, 0.03),
                0.18,
                1,
            ),
            logo(
                "game_logo",
                AssetRef::GameLogo,
                Anchor::BottomLeft,
                (0.02, -0.03),
                0.10,
                2,
            ),
            slot(
                "number",
                text("{ep}", &font, 300.0, 1, Align::Right),
                Anchor::TopRight,
                (-0.02, 0.01),
                0.30,
                3,
            ),
        ])
    }

    /// Frame, the title centred in the lower third, small logos in the top
    /// corners, the number in a badge under the right one.
    pub fn big_title(font: AssetRef) -> Self {
        let mut title = slot(
            "title",
            text("{ep_title}", &font, 130.0, 2, Align::Center),
            Anchor::BottomCenter,
            (0.0, -0.05),
            0.92,
            4,
        );
        if let SlotKind::Text(t) = &mut title.kind {
            t.uppercase = true;
        }
        let mut badge = slot(
            "number_badge",
            SlotKind::Panel {
                colour: [0, 0, 0, 255],
                opacity: 0.7,
                radius: 24.0,
            },
            Anchor::TopRight,
            (-0.02, 0.24),
            0.10,
            2,
        );
        badge.height = Some(0.20);
        // Text 140 px high, centred vertically in the 0.20 high badge.
        let text_h = 140.0 * LINE_HEIGHT / REFERENCE_HEIGHT;
        ThumbLayout::new(vec![
            frame_full(),
            logo(
                "series_logo",
                AssetRef::SeriesLogo,
                Anchor::TopLeft,
                (0.02, 0.03),
                0.12,
                1,
            ),
            logo(
                "game_logo",
                AssetRef::GameLogo,
                Anchor::TopRight,
                (-0.02, 0.03),
                0.10,
                1,
            ),
            badge,
            slot(
                "number",
                text("{ep}", &font, 140.0, 1, Align::Center),
                Anchor::TopRight,
                (-0.02, 0.24 + (0.20 - text_h) / 2.0),
                0.10,
                3,
            ),
            title,
        ])
    }

    /// The frame in the right 60 %, a dark panel on the left with the
    /// series logo, the title and the number stacked.
    pub fn split(font: AssetRef) -> Self {
        let mut frame = slot(
            "frame",
            SlotKind::Frame,
            Anchor::TopRight,
            (0.0, 0.0),
            0.6,
            0,
        );
        frame.height = Some(1.0);
        let mut panel = slot(
            "panel",
            SlotKind::Panel {
                colour: [20, 20, 26, 255],
                opacity: 1.0,
                radius: 0.0,
            },
            Anchor::TopLeft,
            (0.0, 0.0),
            0.4,
            1,
        );
        panel.height = Some(1.0);
        ThumbLayout::new(vec![
            frame,
            panel,
            logo(
                "series_logo",
                AssetRef::SeriesLogo,
                Anchor::TopLeft,
                (0.03, 0.05),
                0.30,
                2,
            ),
            slot(
                "title",
                text("{ep_title}", &font, 90.0, 3, Align::Left),
                Anchor::TopLeft,
                (0.03, 0.34),
                0.34,
                3,
            ),
            slot(
                "number",
                text("{ep}", &font, 220.0, 1, Align::Left),
                Anchor::BottomLeft,
                (0.03, -0.04),
                0.34,
                3,
            ),
        ])
    }

    /// The frame and the episode number only.
    pub fn clean(font: AssetRef) -> Self {
        ThumbLayout::new(vec![
            frame_full(),
            slot(
                "number",
                text("{ep}", &font, 300.0, 1, Align::Right),
                Anchor::TopRight,
                (-0.02, 0.01),
                0.30,
                1,
            ),
        ])
    }

    /// Frame, a big game logo top-left, and two left-aligned lines at the
    /// bottom: the episode title over the game's name, outlined and shadowed
    /// like the numbers.
    pub fn title_game(font: AssetRef) -> Self {
        // Line heights as fractions of the canvas.
        let game_h = 90.0 * LINE_HEIGHT / REFERENCE_HEIGHT;
        ThumbLayout::new(vec![
            frame_full(),
            logo(
                "game_logo",
                AssetRef::GameLogo,
                Anchor::TopLeft,
                (0.02, 0.03),
                0.30,
                1,
            ),
            slot(
                "title",
                number_styled("{ep_title}", &font, 130.0, Align::Left),
                Anchor::BottomLeft,
                (0.03, -0.04 - game_h),
                0.94,
                2,
            ),
            slot(
                "game",
                number_styled("{game}", &font, 90.0, Align::Left),
                Anchor::BottomLeft,
                (0.03, -0.04),
                0.94,
                2,
            ),
        ])
    }

    /// Slots to draw, bottom to top (stable for equal `z`).
    pub fn draw_order(&self) -> Vec<&Slot> {
        let mut v: Vec<&Slot> = self.slots.iter().filter(|s| s.visible).collect();
        v.sort_by_key(|s| s.z);
        v
    }

    /// Every file the layout draws with (images, logos and fonts), once.
    pub fn assets_used(&self) -> Vec<AssetRef> {
        let mut out: Vec<AssetRef> = Vec::new();
        for s in &self.slots {
            let r = match &s.kind {
                SlotKind::Image(a) => Some(a),
                SlotKind::Text(t) => Some(&t.font),
                _ => None,
            };
            if let Some(a) = r
                && !out.contains(a)
            {
                out.push(a.clone());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
