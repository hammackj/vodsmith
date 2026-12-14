//! Styled text overlays in the editor: the window
//! behind Edit > "Add text…" and "Edit text…". The text is one style (font,
//! weight, size, colour, outline, shadow) over one or more lines, centred
//! across the frame with its top at a height the window sets.
//!
//! The window only describes the text; the app draws it to the cached PNG
//! (`vodsmith_media::textblock::cached_png`) and sends the command, so the
//! drawing stays out of the UI code and the command carries the file.

use egui::{Context, DragValue, TextEdit, vec2};
use vodsmith_core::model::{Clip, ClipContent, ClipId};
use vodsmith_core::textblock::{FontSource, Shadow, TextBlock, TextLine, TextStyle};
use vodsmith_core::time::Ns;

use super::{theme, widgets};

/// Line height as a multiple of the size, before the extra gap.
const LINE: f64 = 1.2;
/// The outro's outline and shadow.
const OUTLINE: (f64, [u8; 4]) = (2.0, [0, 0, 0, 190]);
const SHADOW: Shadow = Shadow {
    offset: (3.0, 4.0),
    blur: 14.0,
    colour: [0, 0, 0, 0xc8],
};

/// The window's fields.
#[derive(Clone, Debug, PartialEq)]
pub struct TextForm {
    /// The text overlay being changed; `None` adds a new one.
    pub editing: Option<ClipId>,
    pub text: String,
    /// Font family (fontconfig name).
    pub font: String,
    pub bold: bool,
    /// Size at 1080p.
    pub size: f64,
    pub colour: [u8; 4],
    pub outline: bool,
    pub shadow: bool,
    /// Top of the text, percent of the frame height.
    pub top_pct: f64,
    /// Extra space between lines, at 1080p.
    pub line_gap: f64,
    /// Seconds from the timeline start.
    pub start: f64,
    pub length: f64,
    pub fade_in: f64,
    pub error: Option<String>,
}

impl TextForm {
    /// A new text at the playhead, set up like the outro's thank-you.
    pub fn new(playhead: Ns) -> TextForm {
        TextForm {
            editing: None,
            text: "Thank You\nFor Watching!".into(),
            font: "TikTok Sans".into(),
            bold: true,
            size: 92.0,
            colour: [255, 255, 255, 255],
            outline: true,
            shadow: true,
            top_pct: 700.0 / 1080.0 * 100.0,
            line_gap: 6.0,
            start: playhead.0 as f64 / 1e9,
            length: 5.0,
            fade_in: 1.25,
            error: None,
        }
    }

    /// The window for an existing text overlay, or `None` when `c` is not
    /// one.
    pub fn from_clip(c: &Clip) -> Option<TextForm> {
        let ClipContent::Image {
            place,
            text: Some(block),
            ..
        } = &c.content
        else {
            return None;
        };
        let style = block.styles.first()?;
        let font = match &style.font {
            FontSource::Family(f) | FontSource::File(f) => f.clone(),
        };
        let advance = block.lines.first().map_or(style.size * LINE, |l| l.advance);
        Some(TextForm {
            editing: Some(c.id),
            text: block
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            font,
            bold: style.weight >= 600,
            size: style.size,
            colour: style.colour,
            outline: style.outline.is_some(),
            shadow: style.shadow.is_some(),
            top_pct: place.y * 100.0,
            line_gap: (advance - style.size * LINE).max(0.0),
            start: c.timeline_start.0 as f64 / 1e9,
            length: c.duration.0 as f64 / 1e9,
            fade_in: c.fade_in.0 as f64 / 1e9,
            error: None,
        })
    }

    /// The text block the fields describe.
    pub fn block(&self) -> TextBlock {
        let font = if self.font.contains('/') {
            FontSource::File(self.font.trim().into())
        } else {
            FontSource::Family(self.font.trim().into())
        };
        let style = TextStyle {
            font,
            weight: if self.bold { 700 } else { 400 },
            size: self.size,
            colour: self.colour,
            tracking: 0.0,
            outline: self.outline.then_some(OUTLINE),
            shadow: self.shadow.then_some(SHADOW),
        };
        let advance = self.size * LINE + self.line_gap;
        TextBlock {
            lines: self
                .text
                .lines()
                .map(|l| TextLine {
                    text: l.to_string(),
                    style: 0,
                    before: 0.0,
                    advance,
                })
                .collect(),
            styles: vec![style],
            bottom: 0.0,
        }
    }

    /// Why the fields cannot be used yet.
    pub fn problem(&self) -> Option<&'static str> {
        if self.text.trim().is_empty() {
            Some("Type some text.")
        } else if self.font.trim().is_empty() {
            Some("Name a font.")
        } else if self.length <= 0.0 {
            Some("The length must be above zero.")
        } else {
            None
        }
    }
}

/// What the window asks for this frame.
pub enum FormOutcome {
    None,
    Submit(TextForm),
    Close,
}

/// Draws the window. `Submit` carries the fields; the app keeps the window
/// open with an error if the text cannot be placed.
pub fn show(ctx: &Context, form: &mut TextForm) -> FormOutcome {
    let mut open = true;
    let mut outcome = FormOutcome::None;
    let title = if form.editing.is_some() {
        "Edit text"
    } else {
        "Add text"
    };
    egui::Window::new(title)
        .id(egui::Id::NULL.with("text_form_window"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .show(ctx, |ui| {
            ui.set_width(360.0);
            egui::Grid::new("text_form_grid")
                .num_columns(2)
                .spacing([theme::SP_12, theme::SP_8])
                .show(ui, |ui| {
                    ui.label("Text");
                    ui.add(
                        TextEdit::multiline(&mut form.text)
                            .desired_rows(3)
                            .desired_width(240.0),
                    );
                    ui.end_row();

                    ui.label("Font");
                    ui.horizontal(|ui| {
                        ui.add(TextEdit::singleline(&mut form.font).desired_width(160.0));
                        ui.checkbox(&mut form.bold, "Bold");
                    });
                    ui.end_row();

                    ui.label("Size");
                    ui.horizontal(|ui| {
                        ui.add(DragValue::new(&mut form.size).range(8.0..=400.0).speed(1.0));
                        let mut c = egui::Color32::from_rgba_unmultiplied(
                            form.colour[0],
                            form.colour[1],
                            form.colour[2],
                            form.colour[3],
                        );
                        if ui.color_edit_button_srgba(&mut c).changed() {
                            form.colour = c.to_srgba_unmultiplied();
                        }
                    });
                    ui.end_row();

                    ui.label("Look");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut form.outline, "Outline");
                        ui.checkbox(&mut form.shadow, "Shadow");
                    });
                    ui.end_row();

                    ui.label("Top");
                    ui.horizontal(|ui| {
                        ui.add(
                            DragValue::new(&mut form.top_pct)
                                .range(-50.0..=150.0)
                                .speed(0.2)
                                .suffix(" % of the height"),
                        );
                    });
                    ui.end_row();

                    ui.label("Line gap");
                    ui.add(
                        DragValue::new(&mut form.line_gap)
                            .range(0.0..=200.0)
                            .speed(0.5),
                    );
                    ui.end_row();

                    ui.label("Start");
                    ui.add(
                        DragValue::new(&mut form.start)
                            .range(0.0..=36_000.0)
                            .speed(0.1)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.label("Length");
                    ui.add(
                        DragValue::new(&mut form.length)
                            .range(0.1..=36_000.0)
                            .speed(0.1)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.label("Fade in");
                    ui.add(
                        DragValue::new(&mut form.fade_in)
                            .range(0.0..=30.0)
                            .speed(0.05)
                            .suffix(" s"),
                    );
                    ui.end_row();
                });
            if let Some(e) = &form.error {
                ui.colored_label(theme::EV_DEATH, e);
            }
            ui.add_space(theme::SP_8);
            ui.horizontal(|ui| {
                let label = if form.editing.is_some() {
                    "Save"
                } else {
                    "Add"
                };
                let ok = form.problem().is_none();
                if ui
                    .add_enabled_ui(ok, |ui| widgets::primary_button(ui, label, theme::BUTTON_H))
                    .inner
                    .clicked()
                {
                    form.error = None;
                    outcome = FormOutcome::Submit(form.clone());
                }
                if widgets::button(ui, "Cancel").clicked() {
                    outcome = FormOutcome::Close;
                }
                if let Some(p) = form.problem() {
                    ui.label(egui::RichText::new(p).color(theme::TEXT_MUTED));
                }
            });
        });
    if !open {
        return FormOutcome::Close;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_form_is_the_outro_thank_you_and_round_trips_through_a_clip() {
        let f = TextForm::new(Ns(2_000_000_000));
        let b = f.block();
        assert_eq!(b.lines.len(), 2);
        let s = &b.styles[0];
        assert_eq!((s.weight, s.size, s.colour), (700, 92.0, [255; 4]));
        assert_eq!(s.outline, Some(OUTLINE));
        assert_eq!(s.shadow, Some(SHADOW));
        assert!((b.lines[0].advance - (92.0 * 1.2 + 6.0)).abs() < 1e-9);

        let mut c = vodsmith_core::testutil::clip(
            7,
            vodsmith_core::testutil::V1,
            Ns(2_000_000_000),
            Ns(5_000_000_000),
        );
        c.fade_in = Ns(1_250_000_000);
        c.content = ClipContent::Image {
            image: "/t.png".into(),
            place: vodsmith_core::model::OverlayPlace {
                x: 0.0,
                y: f.top_pct / 100.0,
                w: 1.0,
                opacity: 1.0,
            },
            keys: Vec::new(),
            text: Some(b),
            roll: None,
        };
        let back = TextForm::from_clip(&c).unwrap();
        assert_eq!(back.editing, Some(c.id));
        assert_eq!(back.text, f.text);
        assert_eq!(back.block(), f.block());
        assert!((back.top_pct - f.top_pct).abs() < 1e-9);
        assert!((back.line_gap - 6.0).abs() < 1e-9);
        assert_eq!((back.start, back.length, back.fade_in), (2.0, 5.0, 1.25));
    }

    #[test]
    fn problems_are_named() {
        let mut f = TextForm::new(Ns::ZERO);
        assert!(f.problem().is_none());
        f.text = "  ".into();
        assert_eq!(f.problem(), Some("Type some text."));
        f.text = "x".into();
        f.length = 0.0;
        assert!(f.problem().is_some());
    }
}
