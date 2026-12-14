//! Center: letterboxed 16:9 preview with timecode and transport
//! below it.

use std::time::Instant;

use egui::{
    Align2, CentralPanel, Color32, FontId, Frame, Margin, Rect, Sense, Stroke, TextureHandle,
    TextureOptions, Ui, pos2, vec2,
};
use vodsmith_core::time::{FrameRate, Ns};
use vodsmith_engine::FrameSlot;

use crate::ui::censor::{self, CensorState, CensorView};
use crate::ui::crop_overlay::{self, CropState, CropView};
use crate::ui::keymap::{Action, EditOp};
use crate::ui::meter;
use crate::ui::{theme, widgets};

/// Height reserved under the preview for timecode and transport.
const CONTROLS_H: f32 = 128.0;
const PLAY_D: f32 = 44.0;

/// The preview texture and its presentation statistics. One `TextureHandle`
/// lives for the whole session; frames are uploaded with `set` (no
/// reallocation per frame).
#[derive(Default)]
pub struct Preview {
    texture: Option<TextureHandle>,
    shown_seq: u64,
    shown_pos: Ns,
    shown_size: [usize; 2],
    window_start: Option<Instant>,
    window_frames: u32,
    fps: f32,
    /// Frames missing from the sequence during 1x forward playback.
    missing: u64,
    stats: vodsmith_engine::FrameStats,
    /// F12 toggles the debug overlay.
    pub debug: bool,
    /// Pointer state of the short's crop frame and key strip.
    pub crop: CropState,
    /// Pointer state of the censor box and its key strip.
    pub censor: CensorState,
    /// Pointer state of the image overlay box, and the add and edit windows.
    pub overlay: crate::ui::overlay::OverlayState,
    /// Pan drag on a punch-in, the Punch in button and the panel.
    pub zoom: crate::ui::zoom::ZoomState,
    /// Clicking logos and captions to select them, and the title box.
    pub objects: crate::ui::objects::ObjectState,
    /// The audio level meter beside the picture.
    pub meter: crate::ui::meter::MeterState,
}

impl Preview {
    /// A new engine starts its frame sequence at zero again.
    pub fn reset(&mut self) {
        self.shown_seq = 0;
        self.shown_pos = Ns::ZERO;
        self.missing = 0;
        self.stats = Default::default();
    }

    /// Uploads the engine's next queued frame, if any. `normal_play` is true
    /// while playing forward at 1x, when a gap in frame positions means a
    /// frame never reached the screen.
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        slot: &FrameSlot,
        fps: FrameRate,
        normal_play: bool,
    ) {
        let uploaded = slot.take_next(|f| {
            if f.seq == 0 || f.width == 0 {
                return None;
            }
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [f.width as usize, f.height as usize],
                &f.data,
            );
            Some((
                f.seq,
                f.position,
                [f.width as usize, f.height as usize],
                image,
            ))
        });
        let Some(Some((seq, pos, size, image))) = uploaded else {
            return;
        };
        match &mut self.texture {
            Some(t) => t.set(image, TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("preview", image, TextureOptions::LINEAR)),
        }
        if normal_play && self.shown_seq > 0 {
            let step = fps.ns_to_frame_round(pos) - fps.ns_to_frame_round(self.shown_pos);
            // A few frames ahead on consecutive deliveries is a gap; more is
            // a seek or a loop.
            if (2..=5).contains(&step) {
                self.missing += (step - 1) as u64;
            }
        }
        self.shown_seq = seq;
        self.shown_pos = pos;
        self.shown_size = size;
        self.count_presented();
        // More frames waiting (catching up after a stall): come back soon.
        if slot.pending() > 0 {
            ctx.request_repaint();
        }
        self.stats = slot.stats();
    }

    fn count_presented(&mut self) {
        let now = Instant::now();
        let start = *self.window_start.get_or_insert(now);
        self.window_frames += 1;
        let dt = now.duration_since(start).as_secs_f32();
        if dt >= 1.0 {
            self.fps = self.window_frames as f32 / dt;
            self.window_start = Some(now);
            self.window_frames = 0;
        }
    }
}

/// What the center panel shows for the open project.
pub struct View {
    /// Width over height of the project frame (16:9, or 9:16 for a short's
    /// video).
    pub aspect: f32,
    pub position: Ns,
    pub duration: Ns,
    pub fps: FrameRate,
    pub playing: bool,
    pub rate: f64,
    /// The project has game log events (enables Prev / Next event).
    pub has_events: bool,
    /// Text of the event at the playhead, for the badge.
    pub event_badge: Option<String>,
    /// Set while a visible clip plays from the original; replaces
    /// the PROXY badge.
    pub original_badge: Option<String>,
    /// A short is being edited: its 9:16 frame and key strip.
    pub crop: Option<CropView>,
    /// A censor is selected: its box and key strip. Shown when no
    /// short is being edited.
    pub censor: Option<CensorView>,
    /// An image overlay is selected and under the playhead: its box.
    pub overlay: Option<crate::ui::overlay::View>,
    /// The playhead is inside a punch-in: drag the preview to move its
    /// centre.
    pub zoom: Option<crate::ui::zoom::ZoomView>,
    /// The overlays and titles under the playhead, to click and place.
    pub objects: crate::ui::objects::Objects,
    /// The audio level at the playhead while playing.
    pub level: Option<vodsmith_engine::Level>,
}

/// Draws the preview and transport; returns the transport actions clicked.
pub fn show(ui: &mut Ui, preview: &mut Preview, view: &View) -> Vec<Action> {
    let mut actions = Vec::new();
    if ui.input(|i| i.key_pressed(egui::Key::F12)) {
        preview.debug = !preview.debug;
    }
    CentralPanel::default()
        .frame(
            Frame::new()
                .fill(theme::BG)
                .inner_margin(Margin::same(theme::SP_16 as i8)),
        )
        .show(ui, |ui| {
            let avail = ui.available_size();
            let censor_view = view.censor.as_ref().filter(|_| view.crop.is_none());
            let strip_h = if view.crop.is_some() || censor_view.is_some() {
                crop_overlay::STRIP_H + crop_overlay::STRIP_GAP
            } else {
                0.0
            };
            let area = vec2(avail.x, (avail.y - CONTROLS_H - strip_h).max(0.0));
            // The picture leaves room for the level meter on its right.
            let pic = vec2((area.x - meter::WIDTH).max(0.0), area.y);
            let a = if view.aspect > 0.0 {
                view.aspect
            } else {
                16.0 / 9.0
            };
            let (w, h) = if pic.x / pic.y.max(1.0) > a {
                (pic.y * a, pic.y)
            } else {
                (pic.x, pic.x / a)
            };
            let (slot, _) = ui.allocate_exact_size(area, Sense::hover());
            let rect = Rect::from_center_size(slot.center(), vec2(w, h));
            draw_preview(ui, preview, view, rect);
            if preview
                .meter
                .update(view.level.as_ref(), std::time::Instant::now())
            {
                ui.ctx().request_repaint();
            }
            meter::draw(ui, meter::rect_beside(slot, rect), &mut preview.meter);
            if let Some(cv) = &view.crop {
                if !cv.preview {
                    crop_overlay::overlay(ui, rect, cv, &mut preview.crop);
                }
                let strip = Rect::from_min_size(
                    pos2(rect.left(), slot.bottom() + crop_overlay::STRIP_GAP),
                    vec2(rect.width(), crop_overlay::STRIP_H),
                );
                ui.allocate_rect(strip, Sense::hover());
                crop_overlay::strip(ui, strip, cv, &mut preview.crop);
            }
            if let Some(cv) = censor_view {
                censor::overlay(ui, rect, cv, &mut preview.censor);
                let strip = Rect::from_min_size(
                    pos2(rect.left(), slot.bottom() + crop_overlay::STRIP_GAP),
                    vec2(rect.width(), crop_overlay::STRIP_H),
                );
                ui.allocate_rect(strip, Sense::hover());
                censor::strip(ui, strip, cv, &mut preview.censor);
            }
            let picking = view.crop.is_none() && censor_view.is_none() && !preview.censor.draw_mode;
            if picking {
                crate::ui::objects::pick_layer(ui, rect, &view.objects, &mut preview.objects);
            } else {
                preview.objects.targets.clear();
            }
            if let Some(ov) = view.overlay.as_ref().filter(|_| view.crop.is_none()) {
                crate::ui::overlay::overlay(ui, rect, ov, &mut preview.overlay);
            } else {
                preview.overlay.box_rect = None;
                preview.overlay.handle_rect = None;
            }
            let title = view.objects.selected_title().filter(|_| picking);
            match title {
                Some(t) => crate::ui::objects::title_overlay(ui, rect, t, &mut preview.objects),
                None => {
                    preview.objects.title_box = None;
                    preview.objects.title_handle = None;
                }
            }
            let pannable = picking && view.overlay.is_none() && title.is_none();
            if let Some(zv) = view.zoom.as_ref().filter(|_| pannable) {
                crate::ui::zoom::overlay(ui, rect, zv, &mut preview.zoom);
            } else {
                preview.zoom.forget_pan();
            }
            if censor_view.is_none() {
                preview.censor.forget_drawn();
            }
            if preview.censor.draw_mode {
                censor::draw_layer(ui, rect, &mut preview.censor);
            }

            ui.add_space(theme::SP_8);
            ui.vertical_centered(|ui| {
                let fps = view.fps;
                ui.horizontal(|ui| {
                    let text = format!(
                        "{}  /  {}",
                        view.position.to_timecode(fps),
                        view.duration.to_timecode(fps)
                    );
                    let w = ui.fonts_mut(|f| {
                        f.layout_no_wrap(text.clone(), theme::mono(), Color32::WHITE)
                            .size()
                            .x
                    });
                    ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                    ui.label(widgets::mono_text(text).color(theme::TEXT));
                });
                ui.add_space(theme::SP_4);
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() / 2.0 - 300.0).max(0.0));
                    let prev = ui.add_enabled_ui(view.has_events, |ui| {
                        widgets::button(ui, "Prev event")
                            .on_hover_text("Previous game log event (Shift+Up)")
                            .clicked()
                    });
                    if prev.inner {
                        actions.push(Action::PrevEvent);
                    }
                    if play_button(ui, view.playing).clicked() {
                        actions.push(Action::PlayPause);
                    }
                    let next = ui.add_enabled_ui(view.has_events, |ui| {
                        widgets::button(ui, "Next event")
                            .on_hover_text("Next game log event (Shift+Down)")
                            .clicked()
                    });
                    if next.inner {
                        actions.push(Action::NextEvent);
                    }
                    if widgets::button(ui, "Split")
                        .on_hover_text("Split at the playhead (S)")
                        .clicked()
                    {
                        actions.push(Action::Edit(EditOp::Split));
                    }
                    if widgets::button(ui, "Ripple delete")
                        .on_hover_text("Delete the selection and close the gap (Shift+Del)")
                        .clicked()
                    {
                        actions.push(Action::Edit(EditOp::RippleDelete));
                    }
                    let label = if preview.censor.draw_mode {
                        "Cancel draw"
                    } else {
                        "Draw censor"
                    };
                    if widgets::button(ui, label)
                        .on_hover_text(
                            "Drag on the preview to draw a censor box at the playhead (blur, 5 s)",
                        )
                        .clicked()
                    {
                        preview.censor.draw_mode = !preview.censor.draw_mode;
                    }
                    if widgets::button(ui, "Grab frame")
                        .on_hover_text(
                            "Save the frame at the playhead as a JPG from the original (G)",
                        )
                        .clicked()
                    {
                        actions.push(Action::GrabFrame);
                    }
                });
                ui.add_space(theme::SP_4);
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() / 2.0 - 90.0).max(0.0));
                    if widgets::button(ui, "Punch in")
                        .on_hover_text("Zoom in 1.3x for 3 s at the playhead, easing in and out")
                        .clicked()
                    {
                        preview.zoom.punch_here = true;
                    }
                    if widgets::button(ui, "Punch-ins")
                        .on_hover_text("Suggested punch-ins to accept or reject")
                        .clicked()
                    {
                        preview.zoom.panel_open = !preview.zoom.panel_open;
                    }
                });
            });
        });
    actions
}

fn draw_preview(ui: &Ui, preview: &Preview, view: &View, rect: Rect) {
    let painter = ui.painter();
    painter.rect_filled(rect, theme::R_PREVIEW, theme::SURFACE);
    match &preview.texture {
        // "Preview crop": only the short's 9:16 window, full size.
        Some(t) if view.crop.as_ref().is_some_and(|c| c.preview) => {
            let cv = view.crop.as_ref().expect("checked");
            let target = crop_overlay::preview_rect(rect);
            egui::Image::from_texture((t.id(), target.size()))
                .uv(crop_overlay::uv_rect(cv))
                .paint_at(ui, target);
        }
        Some(t) => {
            egui::Image::from_texture((t.id(), rect.size()))
                .corner_radius(theme::R_PREVIEW)
                .paint_at(ui, rect);
        }
        None => {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Loading preview",
                FontId::proportional(theme::BASE_PX),
                theme::TEXT_MUTED,
            );
        }
    }
    painter.rect_stroke(
        rect,
        theme::R_PREVIEW,
        Stroke::new(1.0, theme::BORDER),
        egui::StrokeKind::Inside,
    );
    // Badges: text in the label, not color alone. The game event badge sits
    // on a second row.
    if let Some(text) = &view.event_badge {
        badge(painter, rect.min + vec2(10.0, 36.0), text);
    }
    let source_badge = match &view.original_badge {
        Some(text) => {
            let r = badge(painter, rect.min + vec2(10.0, 10.0), text);
            let id = ui.make_persistent_id("original_badge");
            ui.interact(r, id, Sense::hover()).on_hover_text(
                "Playing the original recording. Scrubbing gets smoother when the proxy is done.",
            );
            r
        }
        None => badge(painter, rect.min + vec2(10.0, 10.0), "PROXY"),
    };
    if view.rate != 1.0 && view.playing {
        badge(
            painter,
            egui::pos2(source_badge.right() + 8.0, rect.min.y + 10.0),
            &format!("{}x", view.rate),
        );
    }
    if preview.debug {
        let text = format!(
            "presented {:.0} fps\nseq {}  {}x{}\nframe @ {}\nengine pos {}\n\
             missing {}  dropped {} (stall {}, full {})\nlate ms {}",
            preview.fps,
            preview.shown_seq,
            preview.shown_size[0],
            preview.shown_size[1],
            preview.shown_pos.to_timecode(view.fps),
            view.position.to_timecode(view.fps),
            preview.missing,
            preview.stats.dropped(),
            preview.stats.catchup_dropped,
            preview.stats.overflow_dropped,
            late_histogram(&preview.stats),
        );
        let galley = painter.layout_no_wrap(text, theme::mono(), theme::PLAYHEAD);
        let r = Rect::from_min_size(
            rect.right_top() + vec2(-galley.size().x - 18.0, 8.0),
            galley.size() + vec2(12.0, 8.0),
        );
        painter.rect_filled(r, 4, Color32::from_black_alpha(200));
        painter.galley(r.min + vec2(6.0, 4.0), galley, theme::PLAYHEAD);
    }
}

/// "<1:812 <2:3 ..." sink lateness buckets.
fn late_histogram(stats: &vodsmith_engine::FrameStats) -> String {
    let mut out = Vec::new();
    for (i, n) in stats.late_hist.iter().enumerate() {
        match vodsmith_engine::LATE_EDGES_MS.get(i) {
            Some(e) => out.push(format!("<{e}:{n}")),
            None => out.push(format!("more:{n}")),
        }
    }
    out.join(" ")
}

fn badge(painter: &egui::Painter, at: egui::Pos2, text: &str) -> Rect {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(11.0), theme::TEXT);
    let rect = Rect::from_min_size(at, galley.size() + vec2(12.0, 6.0));
    painter.rect(
        rect,
        4,
        Color32::from_black_alpha(160),
        Stroke::new(1.0, theme::BORDER),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + vec2(6.0, 3.0), galley, theme::TEXT);
    rect
}

/// 44 px accent circle with a play triangle or pause bars.
fn play_button(ui: &mut Ui, playing: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(PLAY_D, PLAY_D), Sense::click());
    let fill = if resp.hovered() {
        theme::ACCENT.gamma_multiply(0.85)
    } else {
        theme::ACCENT
    };
    let c = rect.center();
    let p = ui.painter();
    p.circle_filled(c, PLAY_D / 2.0, fill);
    if playing {
        for dx in [-5.0, 5.0] {
            p.rect_filled(
                Rect::from_center_size(c + vec2(dx, 0.0), vec2(5.0, 16.0)),
                1,
                theme::ON_ACCENT,
            );
        }
    } else {
        p.add(egui::Shape::convex_polygon(
            vec![
                pos2(c.x - 6.0, c.y - 9.0),
                pos2(c.x - 6.0, c.y + 9.0),
                pos2(c.x + 10.0, c.y),
            ],
            theme::ON_ACCENT,
            Stroke::NONE,
        ));
    }
    resp.on_hover_text("Play / pause (Space)")
}
