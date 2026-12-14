//! The library page's actions and the outro projects: new videos, title
//! ideas, outros and their credit roll.

use super::*;

impl VodsmithApp {
    /// The library folder, if there is one.
    pub(super) fn library_root(&self) -> Option<PathBuf> {
        self.series_store
            .list()
            .ok()
            .and_then(|l| l.root().map(std::path::Path::to_path_buf))
    }

    /// Makes a standalone video: its folder and record in the
    /// library, an empty project titled with its name, open in the editor.
    pub(super) fn new_video(&mut self, ctx: &egui::Context, name: &str) {
        let Some(root) = self.library_root() else {
            self.toast("There is no library folder".to_string(), true);
            return;
        };
        let added = vodsmith_media::videos::VideoList::load_from(&root)
            .and_then(|mut l| l.add(name).map(|(_, dir)| dir));
        match added {
            Ok(dir) => {
                self.create_at(ctx, dir.clone());
                vodsmith_api::hooks::stage(&dir, vodsmith_api::hooks::Stage::ReadyToEdit);
                if self.open.is_some() {
                    self.edit(vodsmith_core::edit::EditCommand::SetMetadata {
                        title: Some(name.to_string()),
                        description: None,
                        tags: None,
                    });
                }
            }
            Err(e) => self.toast(format!("Cannot make the video: {e}"), true),
        }
    }

    /// A title idea picked on the series page: it becomes the
    /// episode's subtitle (the title follows the series' pattern), or with
    /// `None` the ideas are dismissed. The open project is edited in place;
    /// any other episode is opened for the edit (one undo step in its
    /// history), which fails with a toast while another program has it.
    pub(super) fn pick_title(&mut self, dir: &std::path::Path, title: Option<String>) {
        use vodsmith_core::edit::EditCommand;
        let command = |meta: &vodsmith_core::model::VideoMetadata,
                       list: &[vodsmith_core::series::Series]| {
            match &title {
                Some(t) => vodsmith_core::series::set_episode_command(
                    list,
                    meta,
                    meta.series.clone(),
                    meta.episode,
                    Some(t.clone()),
                ),
                None => EditCommand::SetTitleOptions {
                    options: Vec::new(),
                },
            }
        };
        let list = self.series_store.series();
        let same = |a: &std::path::Path| vodsmith_core::io::same_dir(a, dir);
        if let Some(open) = self.open.as_ref()
            && same(open.doc.dir())
        {
            let cmd = command(&open.doc.snapshot().metadata, &list);
            self.edit(cmd);
            return;
        }
        let done = vodsmith_core::session::ProjectSession::open(dir)
            .map_err(|e| e.to_string())
            .and_then(|mut s| {
                let cmd = command(&s.project().metadata, &list);
                s.execute(cmd, vodsmith_core::model::Author::User, None, None)
                    .map_err(|e| e.to_string())
            });
        match (done, &title) {
            (Ok(_), Some(t)) => self.toast(format!("Episode title: {t}"), false),
            (Ok(_), None) => self.toast("Title ideas dismissed".to_string(), false),
            (Err(e), _) => self.toast(format!("Cannot change {}: {e}", dir.display()), true),
        }
    }

    /// The library page's actions: outros and queuing episodes.
    pub(super) fn handle_gallery_action(&mut self, ctx: &egui::Context, a: gallery::GalleryAction) {
        use vodsmith_media::outro;
        match a {
            gallery::GalleryAction::NewOutro { name, games } => {
                let root = self
                    .series_store
                    .list()
                    .ok()
                    .and_then(|l| l.root().map(std::path::Path::to_path_buf));
                match root {
                    Some(root) => self.outro.ui.new_outro(ctx, &root, name, games),
                    None => self.toast("There is no series library folder".to_string(), true),
                }
            }
            gallery::GalleryAction::QueueEpisodes { dirs, unrendered } => {
                self.queue_episodes(&dirs, unrendered);
            }
            gallery::GalleryAction::NewVideo(name) => self.new_video(ctx, &name),
            gallery::GalleryAction::RemoveVideo(id) => {
                let removed = self
                    .library_root()
                    .ok_or_else(|| "no library folder".to_string())
                    .and_then(|root| {
                        vodsmith_media::videos::VideoList::load_from(&root)
                            .and_then(|mut l| l.remove(&id))
                            .map_err(|e| e.to_string())
                    });
                match removed {
                    Ok(to) => self.toast(format!("Moved to {}", to.display()), false),
                    Err(e) => self.toast(format!("Cannot remove the video: {e}"), true),
                }
                self.gallery.refresh(&self.series_store, None);
            }
            gallery::GalleryAction::PickTitle { dir, title } => {
                self.pick_title(&dir, title);
                self.gallery.refresh(&self.series_store, None);
            }
            gallery::GalleryAction::OpenOutro(id) => {
                if let Some(dir) = self.outro_dir(&id) {
                    self.open_path(ctx, &outro::project_of(&dir));
                }
            }
            gallery::GalleryAction::RenderOutro(id) => {
                if let Some(dir) = self.outro_dir(&id) {
                    self.outro.ui.open_render_form(ctx, outro::project_of(&dir));
                }
            }
            gallery::GalleryAction::OutroMembers(id) => {
                if let Some(dir) = self.outro_dir(&id) {
                    self.open_path(ctx, &outro::project_of(&dir));
                    if self.open.is_some() {
                        self.outro.credit_roll_ask = Some(None);
                    }
                }
            }
            gallery::GalleryAction::OutroTake { id, file, take } => {
                if let Some(dir) = self.outro_dir(&id) {
                    let project = outro::project_of(&dir);
                    match outro::use_take(&project, &file, take) {
                        // Opening it queues the take's editing copies (its
                        // audio plays only from them) and shows the result.
                        Ok(what) => {
                            self.toast(what, false);
                            self.open_path(ctx, &project);
                        }
                        Err(e) => self.toast(format!("Outro: {e}"), true),
                    }
                }
            }
            gallery::GalleryAction::RefreshStats { dirs, quiet } => {
                if !self.youtube.refresh_stats(dirs, quiet) && !quiet {
                    self.toast(
                        "Sign in to YouTube first (File → YouTube uploads…)".to_string(),
                        true,
                    );
                }
            }
            _ => {}
        }
    }

    /// The outro project's windows and results.
    pub(super) fn update_outro(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.outro.render_ask) {
            match self.open.as_ref().map(|o| o.doc.dir().to_path_buf()) {
                Some(dir) => self.outro.ui.open_render_form(ctx, dir),
                None => self.toast("Open an outro project first".to_string(), true),
            }
        }
        let open = self
            .open
            .as_ref()
            .map(|o| (o.doc.snapshot().clone(), o.doc.paths().clone()));
        let outs = self
            .outro
            .ui
            .update(ctx, open.as_ref().map(|(p, pa)| (p, pa)));
        for o in outs {
            self.handle_outro(o);
        }
    }

    pub(super) fn handle_outro(&mut self, o: crate::ui::outro::OutroOut) {
        match o {
            crate::ui::outro::OutroOut::Toast(t, e) => self.toast(t, e),
            crate::ui::outro::OutroOut::Created(id) => {
                self.gallery.refresh(&self.series_store, None);
                self.gallery.show_outro(&id);
            }
            crate::ui::outro::OutroOut::Rendered => self.gallery.refresh(&self.series_store, None),
        }
    }

    /// The folder of the outro `id`, or a toast.
    pub(super) fn outro_dir(&mut self, id: &str) -> Option<std::path::PathBuf> {
        let root = self
            .series_store
            .list()
            .ok()
            .and_then(|l| l.root().map(std::path::Path::to_path_buf));
        match root.map(|r| vodsmith_media::outros::OutroList::load_from(&r)) {
            Some(Ok(l)) if l.get(id).is_some() => Some(l.dir_of(id)),
            Some(Ok(_)) => {
                self.toast(format!("There is no outro {id:?}"), true);
                None
            }
            Some(Err(e)) => {
                self.toast(format!("Outros: {e}"), true);
                None
            }
            None => {
                self.toast("There is no series library folder".to_string(), true);
                None
            }
        }
    }

    /// The episode, its paths and its series folder, for a credit roll.
    pub(super) fn credit_roll_inputs(
        &self,
    ) -> Option<(
        vodsmith_core::model::Project,
        vodsmith_core::io::ProjectPaths,
        Option<std::path::PathBuf>,
    )> {
        let open = self.open.as_ref()?;
        let project = open.doc.snapshot().as_ref().clone();
        let series_dir = project.metadata.series.as_deref().and_then(|id| {
            let list = self.series_store.list().ok()?;
            list.dir_of(id).map(std::path::Path::to_path_buf)
        });
        // Where the export is kept: the outro project's `members/`, else the
        // series' `assets/members`.
        let keep = vodsmith_media::outro::keep_dir(open.doc.dir(), series_dir.as_deref());
        Some((project, open.doc.paths().clone(), keep))
    }

    /// The credit roll build: its progress window and, when done, the edit.
    pub(super) fn update_credit_roll(&mut self, ctx: &egui::Context) {
        if let Some(ask) = self.outro.credit_roll_ask.take()
            && let Some((project, paths, dir)) = self.credit_roll_inputs()
        {
            let at = self.timeline.playhead;
            match ask {
                None => self.outro.credit_roll.start(ctx, &project, &paths, dir, at),
                Some(csv) => {
                    self.outro.credit_roll.prepare(&project, &paths, dir, at);
                    self.outro.credit_roll.build(ctx, csv);
                }
            }
        }
        let Some(out) = self.outro.credit_roll.update(ctx) else {
            return;
        };
        for (text, error) in out.toasts {
            self.toast(text, error);
        }
        if let Some(cmd) = out.command
            && let Some(e) = self.edit_reporting(cmd)
        {
            self.toast(format!("Credit roll: {e}"), true);
        }
    }
}
