//! The things on the preview as objects: click a logo or a
//! caption on the preview to select it, click the picture elsewhere to go
//! back to the video.
//!
//! - **Picking**: the image overlays and titles under the playhead, top
//!   first (the first overlay track is drawn on top), are click targets; a
//!   click selects that clip as a click in the timeline would. A click on
//!   the picture outside them, with one selected, selects nothing, which
//!   brings back the video's pan (`zoom`).
//! - **Titles** get a box like an image overlay's: drag the body to move,
//!   the corner handle to resize (the font size). A title placed by hand
//!   keeps its [`TitlePlace`]; every other title of its track with the same
//!   style moves with it, so a short's captions move as one.
//!
//! Where a title is drawn is worked out the way `textoverlay` places it
//! (see `vodsmith_engine::timeline::apply_title`); the width of the text is
//! measured in the UI font, so the box is close, not exact.

use egui::{FontId, Rect, Sense, Stroke, Ui, pos2, vec2};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{ClipContent, ClipId, Project, TitlePlace, TitlePreset, TitleStyle};
use vodsmith_core::time::Ns;

use super::overlay::{Aspects, Rect4};
use super::theme;

const HANDLE: f32 = 12.0;
/// The engine's text box is about this many lines of the font size tall.
const LINE_BOX: f64 = 1.35;
/// Font sizes a resize may reach (pixels at 1080p).
const SIZE_RANGE: (u32, u32) = (12, 400);
/// The engine's title font is wider than the UI's; the box allows for it.
const WIDTH_SLACK: f64 = 1.08;

/// One thing on the preview.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// An image overlay where it is at the playhead.
    Image { clip: ClipId, rect: Rect4 },
    Title {
        clip: ClipId,
        text: String,
        style: TitleStyle,
    },
}

impl Item {
    pub fn clip(&self) -> ClipId {
        match self {
            Item::Image { clip, .. } | Item::Title { clip, .. } => *clip,
        }
    }
}

/// What the preview can pick at the playhead.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Objects {
    /// Top first.
    pub items: Vec<Item>,
    /// The one clip selected in the timeline, when it is one of `items`.
    pub selected: Option<ClipId>,
    /// Width over height of the frame.
    pub frame_aspect: f64,
}

impl Objects {
    /// The selected title, for its box.
    pub fn selected_title(&self) -> Option<&Item> {
        let id = self.selected?;
        self.items
            .iter()
            .find(|i| i.clip() == id && matches!(i, Item::Title { .. }))
    }
}

/// The image overlays and titles under `playhead`, top first.
pub fn at(
    project: &Project,
    playhead: Ns,
    selected: Option<ClipId>,
    aspects: &mut Aspects,
) -> Objects {
    let mut items = Vec::new();
    let overlays = project
        .tracks
        .iter()
        .filter(|t| t.kind == vodsmith_core::model::TrackKind::Overlay);
    for t in overlays {
        for c in project.clips.iter().filter(|c| {
            c.track == t.id && c.timeline_start <= playhead && playhead < c.timeline_end()
        }) {
            match &c.content {
                ClipContent::Title { text, style } => items.push(Item::Title {
                    clip: c.id,
                    text: text.clone(),
                    style: *style,
                }),
                ClipContent::Image { roll: None, .. } => {
                    if let Some(v) = super::overlay::view(project, Some(c.id), playhead, aspects) {
                        items.push(Item::Image {
                            clip: c.id,
                            rect: v.rect,
                        });
                    }
                }
                _ => {}
            }
        }
    }
    let selected = selected.filter(|id| items.iter().any(|i| i.clip() == *id));
    Objects {
        items,
        selected,
        frame_aspect: f64::from(project.settings.width) / f64::from(project.settings.height.max(1)),
    }
}

/// Where a title of `lines` lines whose text is `tw` of the frame width
/// wide is drawn: `[x, y, w, h]`, fractions of the frame.
pub fn title_rect(style: &TitleStyle, lines: usize, tw: f64) -> Rect4 {
    let line = LINE_BOX * f64::from(style.size) / 1080.0;
    let th = (line * lines.max(1) as f64).min(1.0);
    let tw = tw.clamp(0.0, 1.0);
    // `textoverlay` in absolute mode: the free room times the fraction.
    let at = |free: f64, f: f64| (free * f).max(0.0);
    let (x, y) = match style.place {
        Some(p) => {
            let (fx, fy) = p.fractions();
            (at(1.0 - tw, fx), at(1.0 - th, fy))
        }
        None => match style.preset {
            TitlePreset::LowerThird => (at(1.0 - tw, 0.05), at(1.0 - th, (0.93 - line).max(0.5))),
            TitlePreset::Center => ((1.0 - tw) / 2.0, (1.0 - th) / 2.0),
            TitlePreset::Top => ((1.0 - tw) / 2.0, at(1.0 - th, 0.05)),
            TitlePreset::Caption => {
                let y = (vodsmith_engine::reframe::CAPTION_BOTTOM - lines.max(1) as f64 * line)
                    .max(0.5);
                ((1.0 - tw) / 2.0, at(1.0 - th, y))
            }
        },
    };
    [x, y, tw, th]
}

/// The hand placement that draws a box of `w` x `h` with its top-left at
/// `(x, y)` (the inverse of [`title_rect`]).
pub fn place_of(x: f64, y: f64, w: f64, h: f64) -> TitlePlace {
    let f = |at: f64, len: f64| {
        let free = 1.0 - len;
        if free <= 1e-9 { 0.5 } else { at / free }
    };
    TitlePlace::from_fractions(f(x, w), f(y, h))
}

/// The commands that give title `clip` the style `to`: it and every title
/// of its track that had the same style (a short's captions) at once, in
/// one undo step.
pub fn title_command(project: &Project, clip: ClipId, to: TitleStyle) -> Option<EditCommand> {
    let c = project.clip(clip)?;
    let ClipContent::Title { style: from, .. } = &c.content else {
        return None;
    };
    if *from == to {
        return None;
    }
    let mut commands: Vec<EditCommand> = project
        .clips
        .iter()
        .filter(|o| o.track == c.track)
        .filter(|o| matches!(&o.content, ClipContent::Title { style, .. } if style == from))
        .map(|o| EditCommand::EditTitle {
            clip: o.id,
            text: None,
            style: Some(to),
        })
        .collect();
    match commands.len() {
        0 => None,
        1 => commands.pop(),
        _ => Some(EditCommand::Batch { commands }),
    }
}

/// What the pointer did.
#[derive(Clone, Debug, PartialEq)]
pub enum ObjectEvent {
    /// Select this clip; `None`: select nothing (back to the video).
    Select(Option<ClipId>),
    /// A title was moved or resized.
    Title { clip: ClipId, style: TitleStyle },
}

/// A title box drag in progress.
struct Drag {
    resize: bool,
    /// `[x, y, w, h]` when it started.
    from: Rect4,
    /// Pointer travel, fractions of the frame.
    delta: (f64, f64),
}

/// Pointer state between frames, and where things were drawn (the UI tests
/// aim at these).
#[derive(Default)]
pub struct ObjectState {
    drag: Option<Drag>,
    pub events: Vec<ObjectEvent>,
    /// The click targets drawn, `(clip, rect)`, top first.
    pub targets: Vec<(ClipId, Rect)>,
    pub title_box: Option<Rect>,
    pub title_handle: Option<Rect>,
}

/// Where `r` (fractions) is on the preview `frame`.
fn on_screen(frame: Rect, r: Rect4) -> Rect {
    Rect::from_min_size(
        pos2(
            frame.left() + frame.width() * r[0] as f32,
            frame.top() + frame.height() * r[1] as f32,
        ),
        vec2(frame.width() * r[2] as f32, frame.height() * r[3] as f32),
    )
}

/// The box of a title on `frame`, its text measured in the UI font.
fn title_box(ui: &Ui, frame: Rect, text: &str, style: &TitleStyle) -> Rect4 {
    let px = (f64::from(style.size) / 1080.0 * f64::from(frame.height())) as f32;
    let widest = text
        .lines()
        .map(|l| {
            ui.fonts_mut(|f| {
                f.layout_no_wrap(
                    l.to_string(),
                    FontId::proportional(px.max(1.0)),
                    egui::Color32::WHITE,
                )
                .size()
                .x
            })
        })
        .fold(0.0_f32, f32::max);
    let tw = f64::from(widest) * WIDTH_SLACK / f64::from(frame.width().max(1.0));
    title_rect(style, text.lines().count(), tw)
}

/// The click targets of what is not selected, and (with something
/// selected) a click on the rest of the picture that selects nothing. Call
/// before the selected one's box, so its drags stay on top; the video's pan
/// senses drags only, so clicks reach these through it.
pub fn pick_layer(ui: &mut Ui, frame: Rect, objects: &Objects, state: &mut ObjectState) {
    state.targets.clear();
    if let Some(sel) = objects
        .items
        .iter()
        .find(|i| Some(i.clip()) == objects.selected)
    {
        let own = on_screen(
            frame,
            match sel {
                Item::Image { rect, .. } => *rect,
                Item::Title { text, style, .. } => title_box(ui, frame, text, style),
            },
        )
        .expand(HANDLE);
        let bg = ui.interact(frame, ui.make_persistent_id("objects_bg"), Sense::click());
        if bg.clicked() && bg.interact_pointer_pos().is_none_or(|p| !own.contains(p)) {
            state.events.push(ObjectEvent::Select(None));
        }
    }
    // Bottom first, so the top one is registered last and wins.
    for item in objects.items.iter().rev() {
        if Some(item.clip()) == objects.selected {
            continue;
        }
        let r = match item {
            Item::Image { rect, .. } => *rect,
            Item::Title { text, style, .. } => title_box(ui, frame, text, style),
        };
        let r = on_screen(frame, r).intersect(frame);
        if r.width() < 2.0 || r.height() < 2.0 {
            continue;
        }
        state.targets.insert(0, (item.clip(), r));
        let id = ui.make_persistent_id(("object_pick", item.clip().0));
        let resp = ui.interact(r, id, Sense::click());
        if resp.hovered() {
            ui.painter().rect_stroke(
                r,
                0,
                Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.8)),
                egui::StrokeKind::Inside,
            );
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let resp = resp.on_hover_text(match item {
            Item::Image { .. } => "Click to select the picture",
            Item::Title { .. } => "Click to select the text",
        });
        if resp.clicked() {
            state.events.push(ObjectEvent::Select(Some(item.clip())));
        }
    }
}

/// The selected title's box: drag to move, the corner to resize.
pub fn title_overlay(ui: &mut Ui, frame: Rect, item: &Item, state: &mut ObjectState) {
    state.title_box = None;
    state.title_handle = None;
    let Item::Title { clip, text, style } = item else {
        return;
    };
    let from = title_box(ui, frame, text, style);
    let fw = f64::from(frame.width().max(1.0));
    let fh = f64::from(frame.height().max(1.0));
    // The style a drag ends with, and the box it draws.
    let result = |d: &Drag| -> (TitleStyle, Rect4) {
        let [x, y, w, h] = d.from;
        if d.resize {
            // Height follows the pointer's travel down-right, the width with it.
            let k = ((h + d.delta.1).max(0.01) / h.max(1e-6))
                .max((w + d.delta.0).max(0.01) / w.max(1e-6));
            let size = (f64::from(style.size) * k)
                .round()
                .clamp(f64::from(SIZE_RANGE.0), f64::from(SIZE_RANGE.1))
                as u32;
            let k = f64::from(size) / f64::from(style.size.max(1));
            let (nw, nh) = ((w * k).min(1.0), (h * k).min(1.0));
            // Grows from its top-left corner.
            let (nx, ny) = (x.min(1.0 - nw), y.min(1.0 - nh));
            let s = TitleStyle {
                size,
                place: Some(place_of(nx, ny, nw, nh)),
                ..*style
            };
            (s, [nx, ny, nw, nh])
        } else {
            let nx = (x + d.delta.0).clamp(0.0, (1.0 - w).max(0.0));
            let ny = (y + d.delta.1).clamp(0.0, (1.0 - h).max(0.0));
            let s = TitleStyle {
                place: Some(place_of(nx, ny, w, h)),
                ..*style
            };
            (s, [nx, ny, w, h])
        }
    };
    let live = state.drag.as_ref().map_or(from, |d| result(d).1);
    let r = on_screen(frame, live).intersect(frame);
    if r.width() <= 1.0 || r.height() <= 1.0 {
        return;
    }
    state.title_box = Some(r);
    ui.painter()
        .rect_filled(r, 0, theme::ACCENT.gamma_multiply(0.12));
    ui.painter().rect_stroke(
        r,
        0,
        Stroke::new(2.0, theme::ACCENT),
        egui::StrokeKind::Inside,
    );
    let corner = Rect::from_center_size(r.right_bottom(), vec2(HANDLE, HANDLE))
        .intersect(frame.expand(HANDLE));
    state.title_handle = Some(corner);
    for (resize, hit) in [(false, r.shrink(HANDLE / 2.0)), (true, corner)] {
        if hit.width() <= 0.0 || hit.height() <= 0.0 {
            continue;
        }
        let id = ui.make_persistent_id(("title_handle", resize));
        let resp = ui.interact(hit, id, Sense::drag());
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(if resize {
                egui::CursorIcon::ResizeNwSe
            } else {
                egui::CursorIcon::Grab
            });
        }
        if !resize {
            resp.clone()
                .on_hover_text("Drag to move; the corner resizes. Captions move together.");
        }
        if resp.drag_started() {
            state.drag = Some(Drag {
                resize,
                from,
                delta: (0.0, 0.0),
            });
        }
        if resp.dragged()
            && let Some(d) = state.drag.as_mut()
            && d.resize == resize
        {
            let dd = resp.drag_delta();
            d.delta.0 += f64::from(dd.x) / fw;
            d.delta.1 += f64::from(dd.y) / fh;
        }
        if resp.drag_stopped()
            && let Some(d) = state.drag.take()
        {
            state.events.push(ObjectEvent::Title {
                clip: *clip,
                style: result(&d).0,
            });
        }
        if resize {
            ui.painter()
                .rect_filled(hit.shrink(HANDLE * 0.2), 1, theme::ACCENT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(preset: TitlePreset, size: u32, place: Option<TitlePlace>) -> TitleStyle {
        TitleStyle {
            preset,
            size,
            place,
        }
    }

    #[test]
    fn a_placed_title_is_where_textoverlay_puts_it_and_back() {
        let s = style(
            TitlePreset::Caption,
            80,
            Some(TitlePlace::from_fractions(0.25, 0.75)),
        );
        let [x, y, w, h] = title_rect(&s, 2, 0.4);
        assert!((x - 0.6 * 0.25).abs() < 1e-4, "{x}");
        assert!((h - 2.0 * 1.35 * 80.0 / 1080.0).abs() < 1e-9);
        assert!((y - (1.0 - h) * 0.75).abs() < 1e-4, "{y}");
        assert_eq!(place_of(x, y, w, h), s.place.unwrap());
    }

    #[test]
    fn preset_boxes_sit_where_the_engine_draws_them() {
        let c = title_rect(&style(TitlePreset::Center, 64, None), 1, 0.5);
        assert!((c[0] - 0.25).abs() < 1e-9 && (c[1] + c[3] / 2.0 - 0.5).abs() < 1e-9);
        // A caption's bottom is on the caption line (to the engine's own
        // rounding: `textoverlay` gives the free room, not the frame).
        let cap = title_rect(&style(TitlePreset::Caption, 64, None), 1, 0.5);
        let bottom = cap[1] + cap[3];
        assert!(
            (bottom - vodsmith_engine::reframe::CAPTION_BOTTOM).abs() < 0.08,
            "{bottom}"
        );
        assert!((cap[0] - 0.25).abs() < 1e-9);
    }

    #[test]
    fn moving_a_caption_moves_every_caption_of_its_track_alike() {
        use vodsmith_core::testutil::*;
        let mut p = project_with_assets();
        let caption = style(TitlePreset::Caption, 72, None);
        let title = |id: u64, at: i64, text: &str, style: TitleStyle| {
            let mut c = clip(id, O1, secs(at), secs(1));
            c.content = ClipContent::Title {
                text: text.into(),
                style,
            };
            c
        };
        p.clips.extend([
            title(500, 0, "one", caption),
            title(501, 1, "two", caption),
            title(502, 2, "a heading", style(TitlePreset::Top, 90, None)),
        ]);
        let moved = TitleStyle {
            place: Some(TitlePlace::from_fractions(0.5, 0.3)),
            ..caption
        };
        let EditCommand::Batch { commands } = title_command(&p, ClipId(500), moved).unwrap() else {
            panic!()
        };
        let ids: Vec<ClipId> = commands
            .iter()
            .map(|c| match c {
                EditCommand::EditTitle { clip, .. } => *clip,
                _ => panic!("{c:?}"),
            })
            .collect();
        assert_eq!(ids, [ClipId(500), ClipId(501)], "not the heading");
        assert!(title_command(&p, ClipId(500), caption).is_none());
    }
}
