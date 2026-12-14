//! The Shorts panel: crop edits, highlight suggestions, short renders and
//! the shorts' own videos.

use super::*;

/// See `App::short_videos`.
pub(super) struct ShortVideos {
    dir: PathBuf,
    read: Instant,
    map: std::collections::HashMap<vodsmith_core::model::ShortId, PathBuf>,
}

impl VodsmithApp {
    /// The Shorts panel, the crop frame and strip, and what they asked for.
    pub(super) fn show_shorts(
        &mut self,
        ctx: &egui::Context,
        project: &std::sync::Arc<vodsmith_core::model::Project>,
    ) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let events = std::mem::take(&mut self.preview.crop.events);
        let mut out = self
            .shorts
            .apply_crop_events(project, self.timeline.playhead, events);
        let jobs = open.jobs.statuses();
        let suggestions = open.doc.shared().short_suggestions();
        let dir = open.doc.dir().to_path_buf();
        let stale = self
            .short_videos
            .as_ref()
            .is_none_or(|v| v.dir != dir || v.read.elapsed() >= Duration::from_secs(5));
        if stale {
            let map = self
                .library_root()
                .and_then(|root| vodsmith_media::videos::VideoList::load_from(&root).ok())
                .map(|l| {
                    project
                        .shorts
                        .iter()
                        .filter_map(|s| Some((s.id, l.dir_of(&l.of_short(&dir, s.id)?.id))))
                        .collect()
                })
                .unwrap_or_default();
            self.short_videos = Some(ShortVideos {
                dir,
                read: Instant::now(),
                map,
            });
        }
        let open = self.open.as_ref().expect("checked above");
        let videos = &self.short_videos.as_ref().expect("set above").map;
        let input = shorts::Input {
            project,
            in_out: self.timeline.marks.range(),
            selection: self.timeline.selection_span(project),
            jobs: &jobs,
            export_dir: crate::export::export_dir(open.doc.paths(), &project.metadata),
            suggestions: &suggestions,
            suggesting: self.suggest.shorts.is_some(),
            paths: open.doc.paths(),
            videos,
        };
        let panel = self.shorts.show(ctx, &input);
        out.edits.extend(panel.edits);
        out.render = panel.render;
        out.cancel = panel.cancel;
        out.open_folder = panel.open_folder;
        out.seek = panel.seek.or(out.seek);
        // The timeline ruler shows the open suggestions as numbered bands;
        // clicking a number selects that suggestion here and jumps to it.
        self.timeline.suggestions = suggestions.iter().map(|s| s.range).collect();
        if let Some(i) = self.timeline.take_suggestion_click()
            && let Some(s) = suggestions.get(i)
        {
            self.shorts.select_suggestion(&s.id);
            out.seek = Some(s.range.start);
        }
        let play = panel.play;
        let (make_video, open_video) = (panel.make_video, panel.open_video);
        let before: Vec<_> = project.shorts.iter().map(|s| s.id).collect();
        let accepting = !panel.accept.is_empty();
        self.run_short_suggestions(ctx, panel.suggest, panel.accept, panel.reject);
        // Accepted shorts become their own videos.
        if accepting && let Some(open) = self.open.as_ref() {
            let now = open.doc.snapshot().clone();
            let new: Vec<_> = now
                .shorts
                .iter()
                .map(|s| s.id)
                .filter(|id| !before.contains(id))
                .collect();
            for id in new {
                self.make_short_video(id, false);
            }
        }
        if let Some(id) = make_video {
            self.make_short_video(id, true);
        }

        for cmd in out.edits {
            let refused = self.edit_reporting(cmd);
            self.shorts.report(refused);
        }
        if let Some(to) = out.seek {
            self.timeline.playhead = to;
            self.send(vec![Cmd::Seek {
                to,
                mode: vodsmith_engine::SeekMode::Accurate,
            }]);
        }
        if let Some(r) = play {
            self.play_range(r);
        }
        if let Some(id) = out.render {
            self.start_short_render(id);
        }
        if let Some(id) = out.cancel
            && let Some(open) = self.open.as_ref()
        {
            open.jobs
                .cancel_asset(&vodsmith_media::shorts::ShortJob::key(id));
        }
        if let Some(dir) = out.open_folder {
            self.framegrab.launch("xdg-open", &dir);
        }
        if let Some(dir) = open_video {
            self.open_other(ctx, dir);
        }
    }

    /// Suggest / Accept / Reject of the Shorts panel. The list is
    /// the shared session's, so the agent sees what the editor does to it.
    pub(super) fn run_short_suggestions(
        &mut self,
        ctx: &egui::Context,
        suggest: bool,
        accept: Vec<vodsmith_api::ShortSuggestion>,
        reject: Vec<String>,
    ) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let shared = open.doc.shared().clone();
        if !reject.is_empty() {
            shared.discard_short_suggestions(&reject);
        }
        if suggest && self.suggest.shorts.is_none() {
            let (tx, rx) = std::sync::mpsc::channel();
            let (db, limit) = (open.db.clone(), shorts::limit(ctx));
            let (shared, wake) = (shared.clone(), ctx.clone());
            std::thread::spawn(move || {
                let r = vodsmith_api::suggest(&shared, &db, limit).map_err(|e| e.to_string());
                let _ = tx.send(r);
                wake.request_repaint();
            });
            self.suggest.shorts = Some(rx);
        }
        if let Some(rx) = &self.suggest.shorts {
            match rx.try_recv() {
                Ok(done) => {
                    self.suggest.shorts = None;
                    self.shorts.report_suggest(Some(match done {
                        Ok(s) if s.suggestions.is_empty() => {
                            format!("No highlights found. {}", s.warnings.join(" "))
                        }
                        Ok(_) => String::new(),
                        Err(e) => format!("Cannot suggest highlights: {e}"),
                    }));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.suggest.shorts = None,
            }
        }
        if !accept.is_empty() {
            let mut commands: Vec<_> = accept
                .iter()
                .map(|s| vodsmith_api::accept_command(s, None, false))
                .collect();
            let cmd = if commands.len() == 1 {
                commands.remove(0)
            } else {
                vodsmith_core::edit::EditCommand::Batch { commands }
            };
            let refused = self.edit_reporting(cmd);
            if refused.is_none() {
                let ids: Vec<String> = accept.into_iter().map(|s| s.id).collect();
                shared.discard_short_suggestions(&ids);
            }
            self.shorts.report(refused);
        }
    }

    /// Makes short `id` of the open episode its own video and
    /// says so; `one` when the user asked for this one (a toast per
    /// video), else a quieter line for each accepted short.
    pub(super) fn make_short_video(&mut self, id: vodsmith_core::model::ShortId, one: bool) {
        let Some(root) = self.library_root() else {
            self.toast("There is no library folder".to_string(), true);
            return;
        };
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let project = open.doc.snapshot().clone();
        let made = crate::short_video::make(&root, open.doc.paths(), &project, &open.db, id);
        self.short_videos = None;
        let name = project
            .short(id)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        match made {
            Ok(m) if m.existed => {
                if one {
                    self.toast(format!("{name} already has its video"), false);
                }
            }
            Ok(m) => {
                let caps = if m.captions > 0 {
                    format!(", {} caption lines", m.captions)
                } else {
                    String::new()
                };
                self.toast(
                    format!("Made the video of {name} (under the series' Shorts{caps})"),
                    false,
                );
            }
            Err(e) => self.toast(format!("Cannot make the video of {name}: {e:#}"), true),
        }
    }

    /// Queues the render of a short from the project as it is now.
    pub(super) fn start_short_render(&mut self, id: vodsmith_core::model::ShortId) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let project = open.doc.snapshot().clone();
        let paths = open.doc.paths().clone();
        let key = vodsmith_media::shorts::ShortJob::key(id);
        if open
            .jobs
            .statuses()
            .iter()
            .any(|s| s.asset == key && !s.state.is_finished())
        {
            return;
        }
        let dir = crate::export::export_dir(&paths, &project.metadata);
        let renderer = crate::export::short_renderer(paths, vodsmith_engine::EncoderPolicy::Auto);
        match vodsmith_media::shorts::ShortJob::new(
            project,
            id,
            dir,
            None,
            open.db.clone(),
            renderer,
        ) {
            Ok(job) => {
                open.jobs.submit(job);
                self.toast("Rendering the short in the background (see Jobs)", false);
            }
            Err(e) => self.toast(format!("Cannot render the short: {e}"), true),
        }
    }

    /// Saves the open short video's logo and caption layout as `series`'
    /// layout for new short videos (`save`), or clears it.
    pub(super) fn save_short_layout(
        &mut self,
        project: &vodsmith_core::model::Project,
        series: &str,
        save: bool,
    ) {
        let layout = if save {
            match vodsmith_core::shortvideo::layout_of(project) {
                Some(l) => Some(l),
                None => {
                    self.toast("This video has no logo or captions to save", true);
                    return;
                }
            }
        } else {
            None
        };
        let result = self
            .series_store
            .list()
            .and_then(|mut l| l.edit(series, |s| s.short_layout = layout));
        match result {
            Ok(()) => self.toast(
                if save {
                    "New short videos of this series start with this layout"
                } else {
                    "New short videos start with the built-in layout"
                },
                false,
            ),
            Err(e) => self.toast(format!("Short layout not saved: {e}"), true),
        }
    }
}
