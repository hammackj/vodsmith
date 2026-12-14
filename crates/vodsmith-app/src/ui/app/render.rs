//! Render plumbing: the render status the agent reads and adding
//! episodes to the render queue.

use super::*;

impl VodsmithApp {
    /// Writes what renders now (the Export, the queue's entry) for the
    /// agent's `render_status`, about once a second.
    pub(super) fn publish_render_status(&mut self) {
        let (last, had) = self.render_status;
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        let renders: Vec<_> = [self.export.status(), self.render_queue.status()]
            .into_iter()
            .flatten()
            .collect();
        let has = !renders.is_empty();
        if has || had {
            vodsmith_media::render_status::publish(renders);
        }
        self.render_status = (Some(Instant::now()), has);
    }

    /// Episodes from the library into the render queue, as
    /// saved, with their last export's settings.
    pub(super) fn queue_episodes(&mut self, dirs: &[std::path::PathBuf], unrendered: bool) {
        use crate::render_queue as rq;
        let (mut added, mut skipped, mut errors) = (0, 0, Vec::new());
        for dir in dirs {
            let project = match vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(dir))
            {
                Ok(p) => p,
                Err(e) => {
                    errors.push(format!("{}: {e}", dir.display()));
                    continue;
                }
            };
            if unrendered && rq::is_rendered(&project, dir) {
                skipped += 1;
                continue;
            }
            let series_name = project.metadata.series.as_deref().and_then(|id| {
                let list = self.series_store.list().ok()?;
                list.get(id).map(|s| s.name.clone())
            });
            let label = rq::label_of(&project, dir, series_name.as_deref());
            let request = rq::request_for_episode(&project, dir);
            match self.render_queue.add(&project, dir, label, request) {
                Ok(_) => added += 1,
                Err(e) => errors.push(e),
            }
        }
        let mut text = match added {
            0 => "Nothing added to the render queue".to_string(),
            1 => "Added 1 episode to the render queue".to_string(),
            n => format!("Added {n} episodes to the render queue"),
        };
        if skipped > 0 {
            text.push_str(&format!(" ({skipped} already exported)"));
        }
        self.toast(text, false);
        for e in errors {
            self.toast(format!("Render queue: {e}"), true);
        }
        if added > 0 {
            self.render_queue.open_window();
        }
    }

    /// "Add to queue" in the Export dialog: the open project as it is now.
    pub(super) fn queue_open_project(
        &mut self,
        req: crate::export::ExportRequest,
        thumbnails: bool,
    ) {
        let Some(o) = self.open.as_ref() else { return };
        let (project, dir) = (o.doc.snapshot().clone(), o.doc.dir().to_path_buf());
        let series_name = project.metadata.series.as_deref().and_then(|id| {
            let list = self.series_store.list().ok()?;
            list.get(id).map(|s| s.name.clone())
        });
        let label = crate::render_queue::label_of(&project, &dir, series_name.as_deref());
        let request = crate::render_queue::QueuedRequest::from_request(&req, thumbnails);
        match self
            .render_queue
            .add(&project, &dir, label.clone(), request)
        {
            Ok(_) => self.toast(
                format!("{label} is in the render queue (File > Render queue\u{2026})"),
                false,
            ),
            Err(e) => self.toast(format!("Render queue: {e}"), true),
        }
    }
}
