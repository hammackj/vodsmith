//! Opening, creating, leaving and quitting: the project session, the
//! close/quit path, the folder dialogs and the File menu.

use super::*;

impl VodsmithApp {
    /// Opens an existing project, replacing the current one.
    pub(super) fn open_path(&mut self, ctx: &egui::Context, path: &std::path::Path) {
        self.close_project();
        match session::open_session(path) {
            Ok(s) => self.start_session(ctx, s),
            Err(e) => self.toast(format!("{e:#}"), true),
        }
    }

    pub(super) fn create_at(&mut self, ctx: &egui::Context, dir: PathBuf) {
        self.close_project();
        match session::create_session(dir) {
            Ok(s) => {
                self.start_session(ctx, s);
                self.apply_pending_episode();
            }
            Err(e) => self.toast(format!("{e:#}"), true),
        }
        self.pending_episode = None;
    }

    /// Creates the picked episode in its series folder
    /// (`<library>/<series>/episodes/ep<NNN>`) and opens it.
    pub(super) fn new_episode_in_series(
        &mut self,
        ctx: &egui::Context,
        choice: start::EpisodeChoice,
    ) {
        let planned = self
            .series_store
            .list()
            .and_then(|l| l.plan_episode(&choice.series, Some(choice.episode)));
        match planned {
            Ok((_, dir)) => {
                self.pending_episode = Some(choice);
                self.create_at(ctx, dir.clone());
                vodsmith_api::hooks::stage(&dir, vodsmith_api::hooks::Stage::ReadyToEdit);
            }
            Err(e) => self.toast(format!("Cannot create the episode: {e}"), true),
        }
    }

    /// Gives the new project the series, episode and subtitle picked on the
    /// start screen: one user `SetEpisode` (the title follows the series'
    /// pattern).
    pub(super) fn apply_pending_episode(&mut self) {
        let (Some(choice), Some(open)) = (self.pending_episode.take(), self.open.as_ref()) else {
            return;
        };
        let series_id = choice.series.clone();
        let cmd = vodsmith_core::series::set_episode_command(
            &self.series_store.series(),
            &open.doc.snapshot().metadata,
            Some(choice.series),
            Some(choice.episode),
            Some(choice.subtitle),
        );
        self.edit(cmd);
        self.place_series_bookends(Some(series_id));
    }

    /// A new episode of a series that names an intro or outro gets them:
    /// one undo step, the toggles are in the Episode panel.
    pub(super) fn place_series_bookends(&mut self, series: Option<String>) {
        let list = self.series_store.list().ok();
        // A library outro linked to the series (or its game) counts once it
        // is rendered.
        let outros = list
            .as_ref()
            .and_then(|l| l.root())
            .and_then(|r| vodsmith_media::outros::OutroList::load_from(r).ok());
        let sides = series
            .and_then(|id| list.as_ref()?.get(&id).cloned())
            .map(|s| vodsmith_media::bookends::Sides {
                intro: s.intro.is_some(),
                outro: s.outro.is_some()
                    || outros
                        .as_ref()
                        .and_then(|o| o.linked_for(&s))
                        .is_some_and(|l| l.file.is_some()),
            })
            .filter(|s| *s != Default::default());
        if let Some(sides) = sides {
            self.run_bookends(crate::ui::bookends::Action::Add(sides));
        }
    }

    /// Runs an intro/outro action on the open episode and says how it went.
    pub(super) fn run_bookends(&mut self, action: crate::ui::bookends::Action) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        match crate::ui::bookends::run(open, self.rt.handle(), &self.series_store, action) {
            Ok(msg) => {
                self.save = SaveState::Saved;
                self.toast(msg, false);
                self.poll();
            }
            Err(e) => self.toast(format!("Intro/outro: {e}"), true),
        }
    }

    pub(super) fn start_session(
        &mut self,
        ctx: &egui::Context,
        s: vodsmith_core::session::ProjectSession,
    ) {
        match OpenProject::start(s, ctx, self.rt.handle(), self.audio.clone()) {
            Ok((open, warnings)) => {
                for w in warnings {
                    self.toast(format!("Journal: {w}"), true);
                }
                let dir = open.doc.dir().to_path_buf();
                self.recents.retain(|r| *r != dir);
                self.recents.insert(0, dir);
                self.recents.truncate(MAX_RECENT);
                self.timeline = TimelineState::new(false);
                self.timeline.attach_cache(open.db.clone(), ctx.clone());
                self.timeline.marks = marks::load(open.doc.paths());
                self.timeline
                    .restore_ui(&vodsmith_media::upgrade::UiState::load(open.doc.paths()));
                self.transport = Transport::default();
                self.preview.reset();
                self.preview.crop = Default::default();
                self.shorts.reset();
                self.suggest = SuggestRuns::default();
                self.media.reset();
                self.relink.reset();
                self.framegrab.reset();
                self.thumbpick.reset();
                self.trim_ends.reset();
                self.duck_sync.reset();
                self.episode.reset();
                self.assets.reset();
                self.save = SaveState::Saved;
                self.dev.loaded_at = Some(Instant::now());
                self.open = Some(open);
                self.publish_live();
                self.poll();
            }
            Err(e) => self.toast(format!("{e:#}"), true),
        }
    }

    pub(super) fn close_project(&mut self) {
        self.episode.reset();
        self.assets.reset();
        // The cover frame is saved before the gallery reads the folder.
        let cover = self.cover_job(true);
        // Unfinished jobs carry on in the background: they are
        // saved, the running one stops, and once the project is closed the
        // background preparer resumes them where they were.
        let handoff = self.open.as_ref().and_then(|o| {
            let unfinished = o.jobs.statuses().iter().any(|s| !s.state.is_finished());
            o.jobs.shutdown();
            o.jobs.wait_idle(Duration::from_secs(10));
            let saved = vodsmith_media::jobs::read_saved(&o.doc.paths().jobs_file())
                .is_ok_and(|v| v.iter().any(|r| r.error.is_none()));
            (unfinished || saved).then(|| o.doc.dir().to_path_buf())
        });
        // Dropping stops the engine thread and releases the project lock.
        let was_open = self.open.take().is_some();
        if let Some(dir) = handoff {
            vodsmith_api::preparer::global().enqueue_on(self.rt.handle(), dir.clone());
            if !self.handed_off.contains(&dir) {
                self.handed_off.push(dir);
            }
        }
        self.live.clear();
        // A render may have moved a series counter on; episodes were edited.
        if was_open {
            self.gallery.refresh(&self.series_store, cover);
        }
    }

    /// Tells `vodsmith mcp` which episode is open and where its API is.
    pub(super) fn publish_live(&self) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        match open.api_endpoint() {
            Some((port, token)) => self.live.publish(port, token, open.doc.dir().to_path_buf()),
            None => self.live.clear(),
        }
    }

    /// Close episode, Ctrl+W, the Library button.
    pub(super) fn close_episode(&mut self) {
        let ctx = self.episode.ctx().clone();
        self.leave_episode(&ctx, Leave::SeriesPage);
    }

    /// Opens another project (Recent, Open project...) asking first when the
    /// open one has jobs running.
    pub(super) fn open_other(&mut self, ctx: &egui::Context, dir: PathBuf) {
        self.leave_episode(ctx, Leave::Open(dir));
    }

    /// THE CLOSE PATH for leaving the open episode: Close episode, Ctrl+W,
    /// the Library button and File > Switch episode all end here.
    ///
    /// Hook point: when jobs are running this must ask first. Route
    /// it by replacing the body with `self.request_close(CloseReason::..)`
    /// and have the confirmed branch call [`Self::finish_leave`] with the
    /// same `Leave`. Recent and Open project... come here too.
    pub(super) fn leave_episode(&mut self, ctx: &egui::Context, to: Leave) {
        if self.open.is_none() {
            // Nothing open, nothing running: just open it.
            match to {
                Leave::Open(dir) => self.open_path(ctx, &dir),
                Leave::Create(dir) => self.create_at(ctx, dir),
                Leave::SeriesPage => {}
            }
            return;
        }
        self.close.set_ctx(ctx);
        self.request_close(CloseReason::Leave(to));
    }

    /// THE QUIT / CLOSE ENTRY POINT. Window close, Ctrl+Q, the update
    /// notice's Restart and leaving the open episode all call this. With
    /// nothing running it goes ahead at once; with jobs or an export running
    /// it opens the dialog that lists them (Quit/Close/Restart and resume
    /// later, Wait, Cancel).
    pub(in crate::ui) fn request_close(&mut self, reason: CloseReason) {
        if self.close.is_open() {
            return;
        }
        // Leaving an episode never asks: its jobs go on in the background,
        // the render queue does not need it, and an export
        // renders from its own snapshot and finishes wherever the user is.
        let busy = match &reason {
            CloseReason::Leave(_) => false,
            CloseReason::Quit | CloseReason::Restart => {
                self.export.bar().is_some()
                    || self.render_queue.is_rendering()
                    || self.youtube.is_uploading()
                    || self
                        .open
                        .as_ref()
                        .is_some_and(|o| o.jobs.statuses().iter().any(|s| !s.state.is_finished()))
            }
        };
        if busy {
            self.close.begin(reason);
        } else {
            self.complete_close(reason);
        }
    }

    /// The user (or an empty queue) agreed: stop the jobs (they stay saved),
    /// drop a running export, and close.
    pub(super) fn complete_close(&mut self, reason: CloseReason) {
        if matches!(reason, CloseReason::Quit | CloseReason::Restart) {
            self.export.cancel();
            // The queued render starts over next time; the rest stays
            // queued. Leaving an episode does not stop it.
            self.render_queue.stop();
            if let Some(o) = self.open.as_ref() {
                o.jobs.shutdown();
            }
        }
        match reason {
            CloseReason::Quit | CloseReason::Restart => {
                if matches!(reason, CloseReason::Restart)
                    && let Some(appimage) = self.updater.appimage()
                {
                    // Started by `ui::run` once the window has closed.
                    crate::ui::updater::request_restart(appimage);
                }
                self.close.allow_quit = true;
                if let Some(ctx) = self.close.ctx() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            CloseReason::Leave(to) => {
                if let Some(ctx) = self.close.ctx().cloned() {
                    self.finish_leave(&ctx, to);
                }
            }
        }
    }

    /// Window close button and Ctrl+Q.
    pub(super) fn handle_close_signals(&mut self, ctx: &egui::Context) {
        self.close.set_ctx(ctx);
        let requested = ctx.input(|i| i.viewport().close_requested());
        let ctrl_q = ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Q));
        if requested && !self.close.allow_quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if (requested || ctrl_q) && !self.close.allow_quit {
            self.request_close(CloseReason::Quit);
        }
    }

    /// Draws the quit dialog and the Jobs window; acts on the decision.
    pub(super) fn show_jobs_ui(&mut self, ctx: &egui::Context) {
        let queue = if self.jobs_window.is_open() {
            self.render_queue.active()
        } else {
            Vec::new()
        };
        let Some(open) = self.open.as_ref() else {
            // The Tasks window works from the library page too.
            let render = self.render_queue.bar();
            self.jobs_window
                .show(ctx, None, render.as_ref(), &self.agents.0, &queue);
            // The project went away under a pending question (it closed
            // itself): nothing left to ask about.
            if self.close.is_open() && !self.close.is_waiting() {
                self.close.cancel();
            }
            return;
        };
        let (project, jobs) = (open.doc.snapshot().clone(), open.jobs.clone());
        let render = self.export.bar().or_else(|| self.render_queue.bar());
        self.jobs_window.show(
            ctx,
            Some((&project, &jobs)),
            render.as_ref(),
            &self.agents.0,
            &queue,
        );
        match self.close.show(ctx, &project, &jobs, render.as_ref()) {
            Some(Decision::Proceed(reason)) => self.complete_close(reason),
            Some(Decision::Cancel) | None => {}
        }
    }

    /// Leaves the episode without asking: closes it, then shows the
    /// series page of the episode (the library for a loose project) or
    /// opens the other episode.
    pub(super) fn finish_leave(&mut self, ctx: &egui::Context, to: Leave) {
        let series = self
            .open
            .as_ref()
            .and_then(|o| o.doc.snapshot().metadata.series.clone());
        match to {
            Leave::SeriesPage => {
                self.close_project();
                match series {
                    Some(id) => self.gallery.show_series(&id),
                    None => self.gallery.show_library(),
                }
            }
            Leave::Open(dir) => {
                // Falls back to the series page if the episode cannot open.
                match &series {
                    Some(id) => self.gallery.show_series(id),
                    None => self.gallery.show_library(),
                }
                self.open_path(ctx, &dir);
            }
            Leave::Create(dir) => {
                match &series {
                    Some(id) => self.gallery.show_series(id),
                    None => self.gallery.show_library(),
                }
                self.create_at(ctx, dir);
            }
        }
    }

    /// A worker job that saves `.vodsmith/cover.jpg` from the proxy at the
    /// playhead, when the playhead moved since the last cover (and, unless
    /// `force`, a few seconds passed). `None`: nothing to do.
    pub(super) fn cover_job(&mut self, force: bool) -> Option<Box<dyn FnOnce() + Send>> {
        let open = self.open.as_ref()?;
        let at = self.timeline.playhead;
        if !self.cover.due(at, force) {
            return None;
        }
        self.cover.mark(at);
        let project = open.doc.snapshot().clone();
        let paths = vodsmith_core::io::ProjectPaths::new(open.doc.dir());
        Some(Box::new(move || {
            if let Err(e) = vodsmith_media::gallery::save_cover(&project, &paths, at) {
                tracing::debug!("cannot save the cover frame: {e}");
            }
        }))
    }

    /// Saves the cover frame in the background after an edit was saved.
    pub(super) fn save_cover_soon(&mut self) {
        if let Some(job) = self.cover_job(false) {
            std::thread::spawn(job);
        }
    }

    pub(super) fn start_dialog(&mut self, ctx: &egui::Context, which: Dialog) {
        if self.dialogs.open {
            return;
        }
        self.dialogs.open = true;
        let (tx, ctx) = (self.dialogs.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let title = match which {
                Dialog::New => "Choose a folder for the new project",
                Dialog::Open => "Open a VODsmith project folder",
            };
            let picked = rfd::FileDialog::new().set_title(title).pick_folder();
            let _ = tx.send((which, picked));
            ctx.request_repaint();
        });
    }

    pub(super) fn handle_file_action(&mut self, ctx: &egui::Context, a: FileAction) {
        match a {
            FileAction::New => self.start_dialog(ctx, Dialog::New),
            FileAction::Open => self.start_dialog(ctx, Dialog::Open),
            FileAction::Recent(p) => self.leave_episode(ctx, Leave::Open(p)),
            FileAction::Quit => self.request_close(CloseReason::Quit),
            FileAction::Settings => self.settings.open(),
            FileAction::RenderQueue => self.render_queue.open_window(),
            FileAction::Youtube => self.youtube.open_window(),
            FileAction::CloseEpisode => self.leave_episode(ctx, Leave::SeriesPage),
            FileAction::SwitchEpisode(dir) => self.leave_episode(ctx, Leave::Open(dir)),
        }
    }

    pub(super) fn drain_dialogs(&mut self, ctx: &egui::Context) {
        while let Ok((which, picked)) = self.dialogs.rx.try_recv() {
            self.dialogs.open = false;
            let Some(dir) = picked else { continue };
            match which {
                Dialog::Open => self.open_other(ctx, dir),
                Dialog::New => self.leave_episode(ctx, Leave::Create(dir)),
            }
        }
    }
}
