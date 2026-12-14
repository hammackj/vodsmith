//! One frame of the whole editor, as a list of named steps. The order of
//! the steps matters (keys before the panels that act on them, edits
//! before the seek they imply); each step says what it covers.

use super::*;

impl VodsmithApp {
    /// One frame of the whole editor.
    pub(in crate::ui) fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.begin_frame(&ctx);
        self.update_transcript(&ctx);
        self.background_work();
        self.update_keywords(&ctx);
        self.read_keys(&ctx);
        self.update_analysis(&ctx);
        let export_click = self.show_top_bar(ui, &ctx);
        self.update_export(&ctx, export_click);
        self.update_thumbnails(&ctx);
        self.update_frame_grab(&ctx);
        self.update_tools(&ctx);
        self.update_assets(&ctx);
        self.update_media(&ctx);
        self.update_relink(&ctx);
        self.update_cuts();
        self.update_logs();
        self.show_jobs_ui(&ctx);
        self.update_outro(&ctx);
        self.update_settings(&ctx);
        self.editor_requests(&ctx);
        self.update_render_queue(&ctx);
        if self.open.is_none() {
            // The start screen is the gallery, full width: no side panels.
            self.show_start_screen(ui, &ctx);
            self.show_toasts(&ctx);
            return;
        }
        self.show_editor(ui, &ctx);
        self.schedule_repaint(&ctx);
        self.show_toasts(&ctx);
    }

    /// What arrived since the last frame: window close, picked folders,
    /// engine events, the agent's edits and the debug script.
    fn begin_frame(&mut self, ctx: &egui::Context) {
        self.default_transition = crate::ui::timeline::transitions::default_duration(ctx);
        self.handle_close_signals(ctx);
        self.drain_dialogs(ctx);
        self.drain_engine();
        self.apply_external_edits();
        self.run_dev_script();
        self.dev_screenshots(ctx);
    }

    /// Transcript: loads, and claims Delete while words are selected,
    /// before the keymap sees it.
    fn update_transcript(&mut self, ctx: &egui::Context) {
        self.transcript
            .update(ctx, self.open.as_mut(), self.timeline.playhead);
        self.apply_transcript_output();
    }

    /// The Nox sync, automatic transcription and the render status.
    fn background_work(&mut self) {
        #[cfg(feature = "nox")]
        self.nox_events();
        self.auto_transcribe();
        self.publish_render_status();
    }

    /// Transcript keywords: their hits on the timeline and the window.
    fn update_keywords(&mut self, ctx: &egui::Context) {
        self.keywords
            .update(ctx, self.open.as_ref(), self.transcript.generation());
        self.timeline.keywords = self.keywords.hits.clone();
        let kw = self.keywords.show(ctx, self.open.as_ref());
        for (text, error) in kw.toasts {
            self.toast(text, error);
        }
        if let Some(cmd) = kw.edit {
            self.edit(cmd);
        }
    }

    /// Keys first, so this frame's actions reach the engine.
    fn read_keys(&mut self, ctx: &egui::Context) {
        // Delete removes a selected crop key before the keymap sees it.
        self.shorts.claim_delete(ctx);
        self.preview
            .censor
            .claim_delete(ctx, crate::ui::censor::selected(ctx).is_some());
        if self.open.is_some() && !self.thumb_layout.is_open() {
            for a in keymap::read_actions(ctx) {
                self.act(a);
            }
        }
    }

    /// Transcribe / silence / activity runs and what they report.
    fn update_analysis(&mut self, ctx: &egui::Context) {
        let analysis_out = self.analysis.update(ctx, self.open.as_mut());
        for (text, error) in analysis_out.toasts {
            self.toast(text, error);
        }
        if analysis_out.open_settings {
            self.cuts.open_settings();
        }
        for asset in &analysis_out.remember {
            let mut out = crate::ui::media::Outcome::default();
            self.media.remember_roles(asset, &mut out);
            for (text, error) in out.toasts {
                self.toast(text, error);
            }
        }
    }

    /// The top bar and what was clicked in it; the Export click is handed
    /// to [`Self::update_export`].
    fn show_top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) -> Option<ExportClick> {
        let presence = self.agent_state(ctx);
        let name = self.open.as_ref().map(|o| o.doc.name());
        let menu = self.edit_menu();
        let bar = self.export.bar();
        let format = self
            .open
            .as_ref()
            .map(|o| topbar::format_text(&o.doc.snapshot().settings));
        let episode_bar = match self.open.as_ref() {
            Some(o) => {
                let (p, dir) = (o.doc.snapshot().clone(), o.doc.dir().to_path_buf());
                self.episode.update(&self.series_store, &dir, &p);
                self.episode.bar(&p, &dir)
            }
            None => EpisodeBar::default(),
        };
        let jobs_chip = self.jobs_chip();
        let queue_chip = self.render_queue.chip().or_else(|| self.youtube.chip());
        self.updater.update(ctx);
        let update_notice = self.updater.notice();
        let picked = topbar::show(
            ui,
            name.as_deref(),
            format.as_deref(),
            &self.save,
            &self.recents,
            &menu,
            bar.as_ref(),
            presence,
            self.relink.offline_count(),
            &episode_bar,
            jobs_chip.as_deref(),
            queue_chip.as_deref(),
            self.analysis.view(),
            update_notice.as_ref(),
        );
        match (picked.update, &update_notice) {
            (Some(topbar::UpdateClick::Restart), _) => {
                self.close.set_ctx(ctx);
                self.request_close(CloseReason::Restart);
            }
            (
                Some(topbar::UpdateClick::Notes),
                Some(crate::ui::updater::Notice::Ready { notes_url, .. }),
            ) => {
                if vodsmith_media::dirs::desktop_allowed()
                    && let Err(e) = crate::desktop::spawn_detached(
                        std::process::Command::new("xdg-open").arg(notes_url),
                    )
                {
                    self.toast(format!("Cannot open the release notes: {e}"), true);
                }
            }
            (Some(topbar::UpdateClick::Dismiss), _) => self.updater.dismiss(),
            _ => {}
        }
        if picked.queue {
            if self.render_queue.chip().is_none() && self.youtube.chip().is_some() {
                self.youtube.open_window();
            } else {
                self.render_queue.open_window();
            }
        }
        if let Some(r) = picked.analysis {
            self.analysis.request(r);
        }
        if picked.jobs {
            self.jobs_window.toggle();
        }
        if picked.agent {
            self.agent.open_connect();
        }
        self.agent.connect_dialog(ctx, presence);
        if let Some((rect, clicked)) = picked.crumb {
            self.episode.set_anchor(rect);
            if clicked {
                self.episode.toggle();
            }
        }
        if picked.relink {
            self.relink.open_dialog();
        }
        if picked.shorts {
            self.shorts.toggle();
        }
        if let Some(a) = picked.file {
            self.handle_file_action(ctx, a);
        }
        if let Some(a) = picked.edit {
            self.act(a);
        }
        picked.export
    }

    /// Export: the dialog, the background render, its toasts.
    fn update_export(&mut self, ctx: &egui::Context, click: Option<ExportClick>) {
        match click {
            Some(ExportClick::Open) => {
                if let Some(o) = self.open.as_ref() {
                    self.export.open_dialog(
                        o.doc.snapshot(),
                        o.doc.paths(),
                        self.timeline.marks.range(),
                    );
                }
            }
            Some(ExportClick::Cancel) => self.export.cancel(),
            None => {}
        }
        let export_out = self.export.update(
            ctx,
            self.open
                .as_ref()
                .map(|o| (o.doc.snapshot(), o.doc.paths())),
        );
        for (text, error) in export_out.toasts {
            self.toast(text, error);
        }
        if let Some((req, thumbnails)) = export_out.queued {
            self.queue_open_project(req, thumbnails);
        }
        if let Some((dir, project)) = export_out.candidates
            && self.open.as_ref().is_some_and(|o| o.doc.dir() == project)
        {
            self.thumbpick.offer(dir);
        }
    }

    /// Pick a thumbnail from the export candidates.
    fn update_thumbnails(&mut self, ctx: &egui::Context) {
        let (from_panel, from_card) = (
            self.episode.take_thumb_request(),
            self.thumbpick.take_request(),
        );
        if (from_panel || from_card)
            && let Some(o) = self.open.as_ref()
        {
            self.thumbpick
                .open(o.doc.snapshot(), o.doc.paths(), &self.series_store);
        }
        let pick_out = self.thumbpick.update(ctx);
        for (text, error) in pick_out.toasts {
            self.toast(text, error);
        }
        if let Some(kra) = pick_out.krita {
            self.framegrab.launch("krita", &kra);
        }
        for (program, path) in pick_out.launch {
            self.framegrab.launch(program, &path);
        }
        if let (Some(img), Some(o)) = (pick_out.pick, self.open.as_ref()) {
            self.framegrab
                .open_dialog(img, o.doc.snapshot(), o.doc.paths());
        }
    }

    /// Frame grab and Make thumbnail: worker results, the card and the
    /// dialog.
    fn update_frame_grab(&mut self, ctx: &egui::Context) {
        let grab_out = {
            let open = self.open.as_ref();
            let project = open.map(|o| o.doc.snapshot().clone());
            let paths = open.map(|o| o.doc.paths().clone());
            let shared = open.map(|o| o.doc.shared().clone());
            self.framegrab
                .update(ctx, project.as_deref(), paths.as_ref(), shared.as_ref())
        };
        for (text, error) in grab_out.toasts {
            self.toast(text, error);
        }
        if grab_out.edited {
            self.save = SaveState::Saved;
            self.poll();
        }
    }

    /// Trim dead ends, the ducking sync and the gain presets window.
    fn update_tools(&mut self, ctx: &egui::Context) {
        self.update_trim_ends(ctx);
        if let Some(cmd) = self
            .duck_sync
            .update(ctx, self.rt.handle(), self.open.as_ref())
            && let Some(open) = self.open.as_mut()
        {
            let result = open.edit(cmd);
            self.finish_edit(result);
        }
        self.gain_presets.show(ctx);
    }

    /// Series assets: follow the project; while the Assets tab shows a
    /// series, dropped files go to it instead of the media panel. Then the
    /// tab's results (and those of a drag released on the timeline) and the
    /// thumbnail layout editor.
    fn update_assets(&mut self, ctx: &egui::Context) {
        if let Some(o) = self.open.as_ref() {
            self.assets
                .update(&self.series_store, o.doc.dir(), o.doc.snapshot());
        }
        self.media.drops_to_assets = self.layout.left_open
            && self.left_tab == panels::left::Tab::Assets
            && self.assets.has_series();
        if self.media.drops_to_assets {
            let dropped: Vec<PathBuf> = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect()
            });
            self.assets.add_dropped(dropped);
        }

        let assets_out = self.assets.take_outcome();
        for (text, error) in assets_out.toasts {
            self.toast(text, error);
        }
        if let Some(dir) = assets_out.reveal {
            self.framegrab.launch("xdg-open", &dir);
        }
        if !assets_out.import.is_empty() {
            self.media.add_paths(assets_out.import);
        }
        // Thumbnail layout editor.
        if let Some(id) = assets_out.edit_layout
            && let Err(e) = self.thumb_layout.open(&self.series_store, &id)
        {
            self.toast(format!("Cannot open the thumbnail layout: {e}"), true);
        }
        for (text, error) in self.thumb_layout.show(ctx).toasts {
            self.toast(text, error);
        }
    }

    /// Ingest: drops, probe results, role dialog, finished jobs.
    fn update_media(&mut self, ctx: &egui::Context) {
        let media_out = self
            .media
            .update(ctx, self.open.as_mut(), self.timeline.playhead);
        for (text, error) in media_out.toasts {
            self.toast(text, error);
        }
        if media_out.edited {
            self.save = SaveState::Saved;
            self.poll();
        }
    }

    /// Offline originals: stat-only state, the Relink dialog.
    fn update_relink(&mut self, ctx: &egui::Context) {
        let relink_out = self.relink.update(ctx, self.open.as_mut());
        self.media.offline = self.relink.offline_ids();
        for (text, error) in relink_out.toasts {
            self.toast(text, error);
        }
        if relink_out.edited {
            self.save = SaveState::Saved;
            self.poll();
        }
    }

    /// Suggested cuts: background run results, card clicks.
    fn update_cuts(&mut self) {
        let cuts_out = self.cuts.update(self.open.as_mut());
        for (text, error) in cuts_out.toasts {
            self.toast(text, error);
        }
        if cuts_out.edited {
            self.save = SaveState::Saved;
            self.poll();
        }
        if let Some(to) = self.cuts.take_seek() {
            self.timeline.playhead = to;
            self.send(vec![Cmd::Seek {
                to,
                mode: vodsmith_engine::SeekMode::Accurate,
            }]);
        }
    }

    /// Game logs: attach edits, cached events for the lane.
    fn update_logs(&mut self) {
        let logs_out = self.logs.update(
            self.open.as_mut(),
            self.timeline.playhead,
            self.timeline.selected_event,
        );
        for (text, error) in logs_out.toasts {
            self.toast(text, error);
        }
        if let Some(set) = logs_out.events {
            self.timeline.view.event_snaps = set.bounds.clone();
            if self
                .timeline
                .selected_event
                .is_some_and(|k| set.get(k).is_none())
            {
                self.timeline.selected_event = None;
            }
            self.timeline.events = set;
        }
        if logs_out.edited {
            self.save = SaveState::Saved;
            self.poll();
        }
    }

    /// File > Settings…: its edit to the project font, and a new default
    /// font rebuilds the preview so titles show it.
    fn update_settings(&mut self, ctx: &egui::Context) {
        let project_font = self
            .open
            .as_ref()
            .map(|o| o.doc.snapshot().settings.font.clone());
        if let Some(cmd) = self
            .settings
            .update(ctx, project_font.as_ref().map(|f| f.as_deref()))
        {
            self.edit(cmd);
        }
        if self.settings.take_font_changed()
            && let Some(o) = self.open.as_ref()
        {
            o.reload_engine(self.timeline.playhead);
        }
    }

    /// The render queue and the YouTube uploads: their windows, toasts and
    /// "Upload when done" hand-offs.
    fn update_render_queue(&mut self, ctx: &egui::Context) {
        let queue_out = {
            let open = self
                .open
                .as_ref()
                .map(|o| (o.doc.snapshot().clone(), o.doc.paths().clone()));
            let busy = self.export.bar().is_some();
            self.render_queue
                .update(ctx, open.as_ref().map(|(p, pa)| (p, pa)), busy)
        };
        for (text, error) in queue_out.toasts {
            self.toast(text, error);
        }
        // "Upload when done": the YouTube worker takes it.
        for (dir, label) in queue_out.uploads {
            match self.youtube.upload_after_render(dir, label.clone()) {
                Ok(()) => self.toast(format!("{label}: uploading to YouTube"), false),
                Err(e) => self.toast(e, true),
            }
        }
        for (text, error) in self.youtube.update(ctx).toasts {
            self.toast(text, error);
        }
    }

    /// No project open: the gallery and what was picked on it.
    fn show_start_screen(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        match self.gallery.show(ui, &self.recents, &self.series_store) {
            Some(gallery::GalleryAction::File(a)) => self.handle_file_action(ctx, a),
            // The episode goes into its series folder, no directory to
            // ask for.
            Some(gallery::GalleryAction::NewEpisode(choice)) => {
                self.new_episode_in_series(ctx, choice);
            }
            Some(gallery::GalleryAction::EditLayout(id)) => {
                if let Err(e) = self.thumb_layout.open(&self.series_store, &id) {
                    self.toast(format!("Cannot open the thumbnail layout: {e}"), true);
                }
            }
            Some(a) => self.handle_gallery_action(ctx, a),
            None => {}
        }
    }

    /// A project is open: the panels, the preview and its tools, then
    /// what the timeline and the inspectors asked for.
    fn show_editor(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let project = open.doc.snapshot().clone();
        self.show_panels(ui, ctx, &project);
        self.show_shorts(ctx, &project);
        self.show_censor(ctx, &project);
        self.show_zoom(ctx, &project);
        self.show_overlay(ctx, &project);
        self.show_text_form(ctx);
        self.update_credit_roll(ctx);
        self.apply_transcript_output();
        self.apply_timeline_requests(ctx, &project);
        self.show_inspectors(ctx, &project);
        if let Some((to, mode)) = self.timeline.take_seek() {
            self.send(vec![Cmd::Seek { to, mode }]);
        }
    }

    /// The timeline, the side panels and the preview with its transport.
    fn show_panels(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        project: &std::sync::Arc<vodsmith_core::model::Project>,
    ) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        self.preview.update(
            ctx,
            open.engine.frame(),
            project.settings.fps,
            self.transport.playing && self.transport.rate == 1.0,
        );
        panels::timeline::show(
            ui,
            &mut self.layout.timeline_open,
            Some(project),
            &mut self.timeline,
        );
        panels::left::show(
            ui,
            &mut self.layout.left_open,
            &mut self.left_tab,
            &mut self.media,
            &mut self.logs,
            &mut self.analysis,
            &mut self.assets,
            Some(project),
            Some(&open.jobs),
        );
        // A dragged audio or video asset released outside the tab is dropped
        // on the timeline: import it like any other media.
        self.assets.finish_drag(ctx);
        panels::right::show(
            ui,
            &mut self.layout.right_open,
            &mut self.transcript,
            &mut self.cuts,
            &mut self.agent,
            &self.analysis,
            Some(project),
            &mut self.timeline.selection,
        );
        let Some(view) = self.preview_view(ctx, project) else {
            return;
        };
        let actions = panels::center::show(ui, &mut self.preview, &view);
        for a in actions {
            self.act(a);
        }
    }

    /// What the preview shows over the frame: crop, censor, overlay and
    /// zoom boxes, the level meter and the badges.
    fn preview_view(
        &mut self,
        ctx: &egui::Context,
        project: &vodsmith_core::model::Project,
    ) -> Option<panels::center::View> {
        let open = self.open.as_ref()?;
        let overlay_view = {
            let selected = (self.timeline.selection.clips.len() == 1)
                .then(|| self.timeline.selection.clips.iter().next().copied())
                .flatten();
            crate::ui::overlay::view(
                project,
                selected,
                self.timeline.playhead,
                &mut self.preview.overlay.aspects,
            )
        };
        let objects = crate::ui::objects::at(
            project,
            self.timeline.playhead,
            (self.timeline.selection.clips.len() == 1)
                .then(|| self.timeline.selection.clips.iter().next().copied())
                .flatten(),
            &mut self.preview.overlay.aspects,
        );
        let censor_view = crate::ui::censor::view(
            project,
            crate::ui::censor::selected(ctx),
            self.timeline.playhead,
            self.preview.censor.sel_key,
        );
        Some(panels::center::View {
            aspect: project.settings.width as f32 / project.settings.height.max(1) as f32,
            position: self.timeline.playhead,
            duration: project.timeline_duration(),
            fps: project.settings.fps,
            playing: self.transport.playing,
            rate: self.transport.rate,
            has_events: !self.timeline.events.is_empty(),
            original_badge: open.original_label(self.timeline.playhead),
            crop: self.shorts.crop_view(project, self.timeline.playhead),
            censor: censor_view,
            overlay: overlay_view,
            zoom: crate::ui::zoom::view(project, self.timeline.playhead),
            objects,
            level: self
                .transport
                .playing
                .then(|| open.engine.meter().at(self.timeline.playhead))
                .flatten(),
            event_badge: self
                .timeline
                .events
                .current(self.timeline.playhead)
                .map(|e| {
                    format!(
                        "{}: {}",
                        crate::ui::timeline::events::kind_word(&e.kind).to_uppercase(),
                        e.label
                    )
                }),
        })
    }

    /// What the timeline asked for this frame. Edits first (they sync the
    /// engine); the seek they may imply comes after the inspectors.
    fn apply_timeline_requests(
        &mut self,
        ctx: &egui::Context,
        project: &std::sync::Arc<vodsmith_core::model::Project>,
    ) {
        for op in self.timeline.take_ops() {
            self.run_op(op);
        }
        for cmd in self.timeline.take_edits() {
            self.edit(cmd);
        }
        for text in self.timeline.take_toasts() {
            self.toast(text, false);
        }
        if self.timeline.take_ui_dirty() {
            self.save_timeline_ui(project);
        }
        if let Some((id, at)) = self.timeline.take_audio_request() {
            // Double-click / "Edit..." opens the inspector that fits the clip.
            if project.clip(id).is_some_and(|c| c.is_image()) {
                self.preview.overlay.editing = Some(id);
            } else if !self.clip_audio.open(ctx, project, id, at)
                && !self.fx_inspector.open_clip(ctx, project, id, at)
            {
                self.title_edit.open(ctx, project, id, at);
            }
        }
        if let Some(req) = self.timeline.take_learn_request() {
            self.learn_sound(project, req);
        }
        if let Some((id, at)) = self.timeline.take_transition_request() {
            self.fx_inspector.open_transition(ctx, project, id, at);
        }
        if let Some(id) = self.pending_title_edit.take() {
            let at = ctx.content_rect().center();
            self.title_edit.open(ctx, project, id, at);
        }
    }

    /// The title editor, the Episode panel, the transition and clip audio
    /// popovers: their edits go through the same path.
    fn show_inspectors(
        &mut self,
        ctx: &egui::Context,
        project: &std::sync::Arc<vodsmith_core::model::Project>,
    ) {
        for cmd in self.title_edit.show(ctx, project) {
            self.edit(cmd);
        }
        // Episode panel: title, number, subtitle, description, tags.
        for (field, cmd) in self.episode.show(ctx, project) {
            // A refusal shows under the field, not as a toast.
            let refused = self.edit_reporting(cmd);
            self.episode.report(field, refused);
        }
        if let Some(action) = self.episode.take_bookend_request() {
            self.run_bookends(action);
        }
        if let Some((series, save)) = self.episode.take_short_layout_request() {
            self.save_short_layout(project, &series, save);
        }
        // Transition and video-fade popover.
        for cmd in self.fx_inspector.show(ctx, project) {
            self.edit(cmd);
        }
        // Clip audio popover; its commands go through the same path.
        for cmd in self.clip_audio.show(ctx, project) {
            self.edit(cmd);
        }
    }

    /// Keep frames coming while playing, and for a moment after a command
    /// (the engine only repaints on new frames).
    fn schedule_repaint(&self, ctx: &egui::Context) {
        if self.transport.playing {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if Instant::now() < self.poll_until {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
}
