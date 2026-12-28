//! Edits, undo and the transport: the single path every UI edit takes,
//! the keymap's actions, marks and seeks.

use super::*;

impl VodsmithApp {
    /// "Learn sound here": learns the sound from the clip's own audio track
    /// near the right-click, then has the recordings listened to again.
    pub(super) fn learn_sound(
        &mut self,
        project: &vodsmith_core::model::Project,
        req: crate::ui::timeline::LearnSound,
    ) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let found = project.clip(req.clip).and_then(|c| {
            let stream = c.stream_index?;
            let asset = project.asset(c.asset)?;
            Some((asset.clone(), stream, c.timeline_to_source(req.at)))
        });
        let Some((asset, stream, src)) = found else {
            self.toast("Learn sound: pick an audio clip", true);
            return;
        };
        let label = Some(req.label.as_str()).filter(|l| !l.is_empty());
        let Some(list) = self
            .sounds_path
            .clone()
            .or_else(vodsmith_media::sounds::Sounds::default_path)
        else {
            self.toast("Learn sound: no config folder", true);
            return;
        };
        match crate::rough::learn_sound(
            &list,
            open.doc.paths(),
            &asset,
            stream,
            src,
            &req.id,
            label,
            vodsmith_core::time::Ns::from_secs_f64(req.secs),
            true,
        ) {
            Ok((cue, start)) => {
                self.analysis.listen_again();
                self.toast(
                    format!(
                        "Learned \u{201c}{}\u{201d} from {} of {}; finding it in the recordings",
                        cue.label,
                        start.to_clock(),
                        asset.path.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    false,
                );
            }
            Err(e) => self.toast(format!("Learn sound: {e}"), true),
        }
    }

    /// Applies everything the engine reported since the last frame.
    pub(super) fn drain_engine(&mut self) {
        let mut events = Vec::new();
        if let Some(open) = &self.open {
            while let Some(e) = open.engine.try_event() {
                events.push(e);
            }
        }
        for e in events {
            match e {
                Event::Position(p) => self.on_position(p),
                Event::StateChanged(s) => self.transport.playing = s == PlayState::Playing,
                Event::Eos => self.transport.playing = false,
                Event::Loaded => {
                    if self.dev.autoplay {
                        self.dev.autoplay = false;
                        self.act(Action::PlayPause);
                    }
                }
                Event::Synced(_) => {}
                Event::Error(msg) => self.toast(format!("Playback: {msg}"), true),
            }
        }
    }

    /// The single entry point for UI-originated edits (author: user). Errors
    /// become a toast; a failure to persist also shows in the top bar.
    pub(super) fn edit(&mut self, cmd: vodsmith_core::edit::EditCommand) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let result = open.edit(cmd);
        self.finish_edit(result);
    }

    /// Like [`Self::edit`], but a command the project refuses is handed back
    /// as its message instead of a toast, for the caller to show in place.
    pub(super) fn edit_reporting(
        &mut self,
        cmd: vodsmith_core::edit::EditCommand,
    ) -> Option<String> {
        let open = self.open.as_mut()?;
        match open.edit(cmd) {
            Err(vodsmith_core::session::SessionError::Edit(e)) => {
                tracing::debug!("edit refused: {e}");
                let msg = e.to_string();
                Some(
                    msg.strip_prefix("invalid argument: ")
                        .unwrap_or(&msg)
                        .to_string(),
                )
            }
            other => {
                self.finish_edit(other);
                None
            }
        }
    }

    /// Undo or redo the next step (Ctrl+Z, Ctrl+Shift+Z, Edit menu).
    pub(super) fn undo_redo(&mut self, redo: bool) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let result = if redo { open.redo() } else { open.undo() };
        match result {
            Ok(None) => self.toast(
                if redo {
                    "Nothing to redo"
                } else {
                    "Nothing to undo"
                },
                false,
            ),
            other => self.finish_edit(other.map(|o| o.expect("handled above"))),
        }
    }

    /// Shared tail of every edit: save state, notes and errors as toasts.
    pub(super) fn finish_edit(
        &mut self,
        result: Result<vodsmith_core::session::Outcome, vodsmith_core::session::SessionError>,
    ) {
        match result {
            Ok(out) => {
                self.save = SaveState::Saved;
                self.save_cover_soon();
                for n in out.notes {
                    self.toast(n, false);
                }
                self.poll();
            }
            Err(e) => {
                if !matches!(e, vodsmith_core::session::SessionError::Edit(_)) {
                    self.save = SaveState::Error(e.to_string());
                }
                self.toast(e.to_string(), true);
            }
        }
    }

    /// One edit operation on the selection and playhead.
    pub(super) fn run_op(&mut self, op: EditOp) {
        let Some(open) = &self.open else { return };
        let project = open.doc.snapshot().clone();
        let command = if op == EditOp::AddTransition {
            // With the user's default length rather than one second.
            edit_ops::add_transition(
                &project,
                &self.timeline.selection,
                self.timeline.playhead,
                self.default_transition,
            )
            .map_err(|why| {
                self.toast(why, false);
                ""
            })
        } else {
            edit_ops::command_for(
                op,
                &project,
                &self.timeline.selection,
                self.timeline.playhead,
            )
        };
        match command {
            Ok(cmd) => {
                let new_title = matches!(cmd, vodsmith_core::edit::EditCommand::AddTitle { .. });
                let before = self.newest_title();
                self.edit(cmd);
                if new_title && self.newest_title() != before {
                    self.select_new_title();
                }
            }
            Err("") => {}
            Err(why) => self.toast(why, false),
        }
    }

    /// After adding a title: select it and open the editor next to the
    /// playhead's end of the clip, so the text can be typed straight away.
    pub(super) fn newest_title(&self) -> Option<vodsmith_core::model::ClipId> {
        let open = self.open.as_ref()?;
        open.doc
            .snapshot()
            .clips
            .iter()
            .filter(|c| c.is_title())
            .map(|c| c.id)
            .max()
    }

    pub(super) fn select_new_title(&mut self) {
        let (Some(id), Some(open)) = (self.newest_title(), &self.open) else {
            return;
        };
        let project = open.doc.snapshot().clone();
        self.timeline.selection.select_clip(&project, id, false);
        self.pending_title_edit = Some(id);
    }

    /// Plays `r` from its start and pauses at its end (a suggestion's Play).
    pub(super) fn play_range(&mut self, r: vodsmith_core::time::Range) {
        self.timeline.playhead = r.start;
        self.send(vec![Cmd::Seek {
            to: r.start,
            mode: vodsmith_engine::SeekMode::Accurate,
        }]);
        if !self.transport.playing {
            self.act(Action::PlayPause);
        }
        self.play_until = Some(r.end);
    }

    /// The engine reported the playhead at `p`: follow it (unless the user
    /// is scrubbing), and end a range play once `p` reaches its end.
    pub(super) fn on_position(&mut self, p: Ns) {
        #[cfg(test)]
        {
            self.reported_position = Some(p);
        }
        if !self.timeline.is_scrubbing() {
            self.timeline.playhead = p;
        }
        if let Some(end) = self.play_until
            && p >= end
        {
            self.play_until = None;
            if self.transport.playing {
                self.act(Action::PlayPause);
            }
        }
    }

    pub(super) fn edit_menu(&self) -> topbar::EditMenu {
        let Some(open) = &self.open else {
            return topbar::EditMenu::default();
        };
        topbar::EditMenu {
            enabled: true,
            text_selected: self.selected_text_overlay().is_some(),
            outro_project: vodsmith_media::outro::is_outro_project(open.doc.dir()),
            undo: open.doc.undo_step().map(|s| s.menu_text("Undo")),
            redo: open.doc.redo_step().map(|s| s.menu_text("Redo")),
        }
    }

    pub(super) fn timeline_info(&self) -> Option<(FrameRate, Ns)> {
        let p = self.open.as_ref()?.doc.snapshot();
        Some((p.settings.fps, p.timeline_duration()))
    }

    /// One action: an edit, undo/redo, or a transport action (which updates
    /// the local transport and the engine).
    pub(super) fn act(&mut self, action: Action) {
        match action {
            Action::Edit(op) => return self.run_op(op),
            Action::Undo => return self.undo_redo(false),
            Action::Redo => return self.undo_redo(true),
            Action::CloseEpisode => return self.close_episode(),
            Action::GrabFrame => return self.grab_frame(),
            Action::TrimEnds => return self.trim_ends(),
            Action::GainPresets => return self.gain_presets.open(),
            Action::AddOverlay => return self.open_overlay_form(),
            Action::AddText => {
                let mut form = crate::ui::text_form::TextForm::new(self.timeline.playhead);
                // New text starts in the project's font when one
                // was chosen, here or in Settings.
                if let Some(o) = self.open.as_ref() {
                    let p = o.doc.snapshot();
                    if p.settings.font.is_some()
                        || vodsmith_media::library::default_font().is_some()
                    {
                        form.font = vodsmith_engine::timeline::title_family(p);
                    }
                }
                self.text_form = Some(form);
                return;
            }
            Action::EditText => {
                if let Some(c) = self.selected_text_overlay() {
                    self.text_form = crate::ui::text_form::TextForm::from_clip(&c);
                }
                return;
            }
            Action::CreditRoll => {
                self.outro.credit_roll_ask = Some(None);
                return;
            }
            Action::RenderOutro => {
                self.outro.render_ask = true;
                return;
            }
            Action::AppendOutro => {
                return self.run_bookends(crate::ui::bookends::Action::Add(
                    vodsmith_media::bookends::Sides::OUTRO,
                ));
            }
            Action::CutTool => {
                self.timeline.toggle_cut_tool();
                return;
            }
            Action::Mark(op) => return self.run_mark(op),
            Action::Zoom(op) => {
                if let Some(open) = &self.open {
                    let project = open.doc.snapshot().clone();
                    self.timeline.zoom_op(op, &project);
                }
                return;
            }
            Action::PrevEdit | Action::NextEdit => {
                return self.jump_to_edit_point(action == Action::NextEdit);
            }
            Action::PrevEvent | Action::NextEvent => {
                return self.jump_to_event(action == Action::NextEvent);
            }
            _ => {}
        }
        let Some((fps, dur)) = self.timeline_info() else {
            return;
        };
        // Any transport action ends a suggestion's range play (play_range
        // sets the end again after its own PlayPause).
        self.play_until = None;
        let cmds = self
            .transport
            .apply(action, self.timeline.playhead, fps, dur);
        self.send(cmds);
    }

    /// G and the camera button: saves the frame under the playhead.
    pub(super) fn grab_frame(&mut self) {
        let Some(open) = &self.open else { return };
        let (project, paths) = (open.doc.snapshot().clone(), open.doc.paths().clone());
        let at = self.timeline.playhead;
        let ctx = self.episode.ctx().clone();
        self.framegrab.grab(&ctx, project, paths, at);
    }

    /// E, the timeline button and the Edit menu: starts finding the first and
    /// last word; the result is run in [`Self::update_trim_ends`].
    pub(super) fn trim_ends(&mut self) {
        let Some(open) = &self.open else { return };
        let mut out = crate::ui::trim_ends::Output::default();
        self.trim_ends.start(self.rt.handle(), open, &mut out);
        for (text, error) in out.toasts {
            self.toast(text, error);
        }
    }

    /// Per frame: a finished speech search becomes one edit, the hover
    /// preview follows the button, and the result card shows.
    pub(super) fn update_trim_ends(&mut self, ctx: &egui::Context) {
        if self.timeline.take_trim_request() {
            self.trim_ends();
        }
        let mut out = crate::ui::trim_ends::Output::default();
        self.trim_ends.update(self.open.as_ref(), &mut out);
        self.timeline.trim_preview = match &self.open {
            Some(open) if self.timeline.trim_hover => {
                let settings = vodsmith_media::settings::AnalysisSettings::load(open.doc.paths())
                    .unwrap_or_default();
                self.trim_ends
                    .preview(open.doc.snapshot(), &open.db, &settings)
            }
            _ => Vec::new(),
        };
        if let Some((cmd, summary)) = out.run.take()
            && let Some(open) = self.open.as_mut()
        {
            let result = open.edit(cmd);
            let ok = result.is_ok();
            self.finish_edit(result);
            if ok {
                self.trim_ends.done(summary);
            }
        }
        self.trim_ends.show(ctx, &mut out);
        for (text, error) in std::mem::take(&mut out.toasts) {
            self.toast(text, error);
        }
        if out.undo {
            self.undo_redo(false);
        }
    }

    /// Writes the timeline's lane heights to the episode's UI state (not the
    /// project: no edit, no undo). Reads the file first so other keys stay.
    pub(super) fn save_timeline_ui(&self, project: &vodsmith_core::model::Project) {
        let Some(open) = &self.open else { return };
        let paths = open.doc.paths();
        let mut state = vodsmith_media::upgrade::UiState::load(paths);
        self.timeline.collect_ui(project, &mut state);
        if let Err(e) = state.save(paths) {
            tracing::warn!("cannot save the timeline layout: {e}");
        }
    }

    /// I / O / Alt+I / Alt+O / X: change the In / Out marks and save them.
    pub(super) fn run_mark(&mut self, op: MarkOp) {
        let Some(open) = &self.open else { return };
        let project = open.doc.snapshot().clone();
        let changed = self.timeline.marks.apply(
            op,
            self.timeline.playhead,
            project.settings.fps,
            &project,
            &self.timeline.selection,
        );
        if !changed {
            if op == MarkOp::MarkClip {
                self.toast("No clip under the playhead", false);
            }
            return;
        }
        if let Err(e) = marks::save(open.doc.paths(), self.timeline.marks) {
            tracing::warn!("cannot save In/Out marks: {e}");
        }
    }

    /// Up / Down: seek to the previous / next clip boundary.
    pub(super) fn jump_to_edit_point(&mut self, forward: bool) {
        let Some(open) = &self.open else { return };
        let p = open.doc.snapshot();
        let target = keymap::edit_point_target(
            &p.edit_points(),
            self.timeline.playhead,
            p.settings.fps,
            forward,
        );
        if let Some(to) = target {
            self.timeline.playhead = to;
            self.send(vec![Cmd::Seek {
                to,
                mode: vodsmith_engine::SeekMode::Accurate,
            }]);
        }
    }

    /// Shift+Up / Shift+Down and the transport buttons: seek to the previous
    /// / next game log event and select it.
    pub(super) fn jump_to_event(&mut self, forward: bool) {
        let Some(fps) = self.timeline_info().map(|i| i.0) else {
            return;
        };
        let set = self.timeline.events.clone();
        let target = keymap::edit_point_target(&set.starts, self.timeline.playhead, fps, forward);
        if let Some(to) = target {
            self.timeline.selected_event = set.list.iter().find(|e| e.start == to).map(|e| e.key);
            self.timeline.playhead = to;
            self.send(vec![Cmd::Seek {
                to,
                mode: vodsmith_engine::SeekMode::Accurate,
            }]);
        }
    }

    /// Toasts, the delete, the seek and the range selection the transcript
    /// panel asked for.
    pub(super) fn apply_transcript_output(&mut self) {
        let out = self.transcript.take_output();
        for (text, error) in out.toasts {
            self.toast(text, error);
        }
        if out.keywords {
            self.keywords.open_window();
        }
        for r in out.requests {
            self.analysis.request(r);
        }
        if let Some(cmd) = out.edit {
            self.edit(cmd);
        }
        if let Some(r) = out.range {
            self.timeline.selection.set_range(r.start, r.end);
        }
        if let Some(to) = out.seek {
            self.timeline.playhead = to;
            self.send(vec![Cmd::Seek {
                to,
                mode: vodsmith_engine::SeekMode::Accurate,
            }]);
        }
    }
}
