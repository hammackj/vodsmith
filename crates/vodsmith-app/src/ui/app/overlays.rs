//! What the preview's tools asked for: image and text overlays, censor
//! boxes and punch-ins.

use super::*;

impl VodsmithApp {
    /// Opens the add-image-overlay window with the series' image assets.
    pub(super) fn open_overlay_form(&mut self) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let project = open.doc.snapshot().clone();
        let assets = project
            .metadata
            .series
            .as_deref()
            .and_then(|id| {
                let list = self.series_store.list().ok()?;
                list.dir_of(id).map(std::path::Path::to_path_buf)
            })
            .map(|dir| {
                vodsmith_media::series_assets::list(&dir)
                    .into_iter()
                    .filter(|a| a.kind == vodsmith_media::series_assets::AssetKind::Image)
                    .map(|a| (a.name, a.path))
                    .collect()
            })
            .unwrap_or_default();
        self.preview.overlay.form = Some(crate::ui::overlay::Form::new(
            assets,
            self.timeline.playhead,
        ));
    }

    /// The one selected clip, when it is a styled text overlay.
    pub(super) fn selected_text_overlay(&self) -> Option<vodsmith_core::model::Clip> {
        let open = self.open.as_ref()?;
        let sel = &self.timeline.selection.clips;
        let project = open.doc.snapshot();
        let mut texts = sel.iter().filter_map(|id| project.clip(*id)).filter(|c| {
            matches!(
                &c.content,
                vodsmith_core::model::ClipContent::Image { text: Some(_), .. }
            )
        });
        let first = texts.next()?.clone();
        // Linked partners are selected with a clip; a text has none.
        (sel.len() == 1).then_some(first)
    }

    /// The Add / Edit text window and what it asked for.
    pub(super) fn show_text_form(&mut self, ctx: &egui::Context) {
        let Some(form) = self.text_form.as_mut() else {
            return;
        };
        match crate::ui::text_form::show(ctx, form) {
            crate::ui::text_form::FormOutcome::None => {}
            crate::ui::text_form::FormOutcome::Close => self.text_form = None,
            crate::ui::text_form::FormOutcome::Submit(f) => match self.place_text(&f) {
                Ok(()) => self.text_form = None,
                Err(e) => {
                    if let Some(form) = self.text_form.as_mut() {
                        form.error = Some(e);
                    }
                }
            },
        }
    }

    /// Draws the form's text to its cached PNG and adds or changes the
    /// overlay, as one undo step.
    pub(super) fn place_text(&mut self, f: &crate::ui::text_form::TextForm) -> Result<(), String> {
        use vodsmith_core::edit::EditCommand;
        use vodsmith_core::model::ClipContent;
        let open = self.open.as_ref().ok_or("no episode is open")?;
        let project = open.doc.snapshot().clone();
        let block = f.block();
        let (w, h) = (project.settings.width, project.settings.height);
        let mut fonts = vodsmith_media::textblock::FontCache::default();
        let (png, warnings) =
            vodsmith_media::textblock::cached_png(open.doc.paths(), &block, w, h, &mut fonts)
                .map_err(|e| format!("cannot draw the text: {e}"))?;
        if let Some(w) = warnings.first() {
            return Err(format!("{w}."));
        }
        let image = png.to_string_lossy().into_owned();
        let y = f.top_pct / 100.0;
        let secs = |s: f64| vodsmith_core::time::Ns((s * 1e9).round() as i64);
        let range = vodsmith_core::time::Range::new(secs(f.start), secs(f.start + f.length));
        let cmd = match f.editing.and_then(|id| project.clip(id)) {
            None => vodsmith_core::overlay::add_text_command(
                &project,
                range,
                block,
                image,
                y,
                secs(f.fade_in),
            ),
            Some(c) => {
                let mut commands = Vec::new();
                if let ClipContent::Image {
                    place,
                    text: Some(old),
                    image: old_image,
                    ..
                } = &c.content
                {
                    if *old != block || *old_image != image {
                        commands.push(EditCommand::EditText {
                            clip: c.id,
                            text: block,
                            image,
                        });
                    }
                    if (place.y - y).abs() > 1e-9 {
                        commands.push(EditCommand::EditOverlay {
                            clip: c.id,
                            image: None,
                            place: Some(vodsmith_core::model::OverlayPlace { y, ..*place }),
                            keys: None,
                        });
                    }
                }
                if c.fade_in != secs(f.fade_in) {
                    commands.push(EditCommand::SetClipFades {
                        clips: vec![c.id],
                        fade_in: Some(secs(f.fade_in)),
                        fade_out: None,
                    });
                }
                // Start, then end: a move keeps the length, the trim sets it.
                if c.timeline_start != range.start {
                    commands.push(EditCommand::MoveClips {
                        ids: vec![c.id],
                        delta: range.start - c.timeline_start,
                        to_track: None,
                    });
                }
                if c.duration != range.len() {
                    commands.push(EditCommand::Trim {
                        clip: c.id,
                        edge: vodsmith_core::edit::Edge::Out,
                        to: range.end,
                        ripple: false,
                    });
                }
                match commands.len() {
                    0 => return Ok(()),
                    1 => commands.pop().expect("one"),
                    _ => EditCommand::Batch { commands },
                }
            }
        };
        match self.edit_reporting(cmd) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// What the overlay box, the add window and the edit window asked for.
    pub(super) fn show_overlay(
        &mut self,
        ctx: &egui::Context,
        project: &std::sync::Arc<vodsmith_core::model::Project>,
    ) {
        let mut cmds = Vec::new();
        for ev in std::mem::take(&mut self.preview.overlay.events) {
            cmds.extend(crate::ui::overlay::event_command(project, &ev));
        }
        for ev in std::mem::take(&mut self.preview.objects.events) {
            match ev {
                crate::ui::objects::ObjectEvent::Select(Some(id)) => {
                    self.timeline.selection.select_clip(project, id, false);
                }
                crate::ui::objects::ObjectEvent::Select(None) => self.timeline.selection.clear(),
                crate::ui::objects::ObjectEvent::Title { clip, style } => {
                    cmds.extend(crate::ui::objects::title_command(project, clip, style));
                }
            }
        }
        cmds.extend(self.preview.overlay.show_editor(ctx, project));
        for cmd in cmds {
            if let Some(m) = self.edit_reporting(cmd) {
                self.toast(m, true);
            }
        }
        let mut pick = || {
            rfd::FileDialog::new()
                .set_title("Choose a picture")
                .add_filter("Pictures", &["png", "jpg", "jpeg", "webp"])
                .pick_file()
        };
        if let Some(cmd) = self.preview.overlay.show_form(ctx, project, &mut pick) {
            if let Some(m) = self.edit_reporting(cmd) {
                self.toast(m, true);
            } else if let Some(open) = &self.open {
                // Select what was just added, so its box is on the preview.
                let now = open.doc.snapshot().clone();
                if let Some(id) = now
                    .clips
                    .iter()
                    .filter(|c| c.is_image())
                    .map(|c| c.id)
                    .max()
                {
                    self.timeline.selection.select_clip(&now, id, false);
                }
            }
        }
    }

    /// What the censor box and strip asked for: commands, a seek,
    /// and the selection of a censor that was just drawn.
    pub(super) fn show_censor(
        &mut self,
        ctx: &egui::Context,
        project: &std::sync::Arc<vodsmith_core::model::Project>,
    ) {
        let mut id = crate::ui::censor::selected(ctx);
        if id.is_some_and(|i| project.effect(i).is_none()) {
            // The censor is gone (removed, or undone away): drop the box.
            crate::ui::censor::select(ctx, None);
            self.preview.censor.sel_key = None;
            id = None;
        }
        let mut select = None;
        let out = self
            .preview
            .censor
            .apply(project, id, self.timeline.playhead, &mut select);
        if let Some(s) = select {
            crate::ui::censor::select(ctx, s);
        }
        if let Some(m) = out.error {
            self.toast(m, true);
        }
        for cmd in out.edits {
            if let Some(m) = self.edit_reporting(cmd) {
                self.toast(m, true);
            }
        }
        if let Some(to) = out.seek {
            self.timeline.playhead = to;
            self.send(vec![Cmd::Seek {
                to,
                mode: vodsmith_engine::SeekMode::Accurate,
            }]);
        }
    }

    /// Punch in at the playhead, the pan drag on the preview and the
    /// Punch-ins panel.
    pub(super) fn show_zoom(
        &mut self,
        ctx: &egui::Context,
        project: &std::sync::Arc<vodsmith_core::model::Project>,
    ) {
        use crate::ui::zoom::{self, ZoomEvent};
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let shared = open.doc.shared().clone();
        let db = open.db.clone();
        let mut cmds = Vec::new();
        if std::mem::take(&mut self.preview.zoom.punch_here) {
            match vodsmith_core::zoom::punch_in_command(
                project,
                None,
                self.timeline.playhead,
                None,
                None,
                None,
            ) {
                Ok(c) => cmds.push(c),
                Err(e) => self.toast(e, true),
            }
        }
        for ev in std::mem::take(&mut self.preview.zoom.events) {
            cmds.extend(match ev {
                ZoomEvent::Pan {
                    effect,
                    rel,
                    cx,
                    cy,
                } => zoom::pan_command(project, effect, rel, cx, cy),
                ZoomEvent::Scale { effect, rel, scale } => {
                    zoom::scale_command(project, effect, rel, scale)
                }
                ZoomEvent::Place {
                    effect,
                    rel,
                    scale,
                    cx,
                    cy,
                } => zoom::place_command(project, effect, rel, Some(scale), cx, cy),
            });
        }
        let suggestions = shared.punch_in_suggestions();
        let input = zoom::Input {
            project,
            suggestions: &suggestions,
            suggesting: self.suggest.punch_ins.is_some(),
        };
        let panel = self.preview.zoom.show(ctx, &input);
        if !panel.reject.is_empty() {
            shared.discard_punch_in_suggestions(&panel.reject);
        }
        if panel.suggest && self.suggest.punch_ins.is_none() {
            let (tx, rx) = std::sync::mpsc::channel();
            let db = db.clone();
            let (shared, wake) = (shared.clone(), ctx.clone());
            std::thread::spawn(move || {
                let r = vodsmith_api::suggest_punch_ins(&shared, &db).map_err(|e| e.to_string());
                let _ = tx.send(r);
                wake.request_repaint();
            });
            self.suggest.punch_ins = Some(rx);
        }
        if let Some(rx) = &self.suggest.punch_ins {
            match rx.try_recv() {
                Ok(done) => {
                    self.suggest.punch_ins = None;
                    self.preview.zoom.report_suggest(Some(match done {
                        Ok(s) if s.suggestions.is_empty() => {
                            format!("No punch-ins found. {}", s.warnings.join(" "))
                        }
                        Ok(_) => String::new(),
                        Err(e) => format!("Cannot suggest punch-ins: {e}"),
                    }));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.suggest.punch_ins = None,
            }
        }
        if let Some(to) = panel.seek {
            self.timeline.playhead = to;
            self.send(vec![Cmd::Seek {
                to,
                mode: vodsmith_engine::SeekMode::Accurate,
            }]);
        }
        for cmd in cmds {
            if let Some(e) = self.edit_reporting(cmd) {
                self.toast(e, true);
            }
        }
        if !panel.accept.is_empty() {
            let built: Result<Vec<_>, _> = panel
                .accept
                .iter()
                .map(|s| vodsmith_api::accept_punch_in_command(project, s))
                .collect();
            let refused = match built {
                Ok(mut commands) => {
                    let cmd = if commands.len() == 1 {
                        commands.remove(0)
                    } else {
                        vodsmith_core::edit::EditCommand::Batch { commands }
                    };
                    self.edit_reporting(cmd)
                }
                Err(e) => Some(e),
            };
            if refused.is_none() {
                let ids: Vec<String> = panel.accept.into_iter().map(|s| s.id).collect();
                shared.discard_punch_in_suggestions(&ids);
            }
            self.preview.zoom.report(refused);
        }
    }
}
