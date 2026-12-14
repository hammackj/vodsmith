//! Keeping up with work done outside this frame: the agent (its edits,
//! presence, requests to the editor and background work) and automatic
//! transcription.

use super::*;

impl VodsmithApp {
    /// Transcribes the open episode's recordings once their proxy audio is
    /// built, like preparing it does: every few seconds, each
    /// recording at most once a session (a cancelled or failed one is left
    /// to the Transcribe button). Nothing without a model or the feature.
    pub(super) fn auto_transcribe(&mut self) {
        let Some(open) = self.open.as_ref() else {
            self.auto_transcribe = None;
            return;
        };
        let dir = open.doc.dir().to_path_buf();
        let fresh = self
            .auto_transcribe
            .as_ref()
            .is_none_or(|(d, ..)| *d != dir);
        if fresh {
            self.auto_transcribe = Some((dir, Vec::new(), Instant::now()));
        }
        let (_, tried, last) = self.auto_transcribe.as_mut().expect("set above");
        if !fresh && last.elapsed() < Duration::from_secs(5) {
            return;
        }
        *last = Instant::now();
        let project = open.doc.snapshot().clone();
        if let Ok(keys) = vodsmith_media::transcribing::submit_missing(
            &open.jobs,
            &open.db,
            open.doc.paths(),
            &project,
            tried,
        ) {
            tried.extend(keys);
        }
    }

    /// The agent's requests: start the render queue,
    /// open a project. Looked for every half second while an agent is
    /// connected.
    pub(super) fn editor_requests(&mut self, ctx: &egui::Context) {
        use vodsmith_api::editor::{Answer, Request};
        if !self.editor_box.is_enabled() {
            return;
        }
        if !self.agents.0.is_empty() {
            ctx.request_repaint_after(vodsmith_api::editor::LOOK_EVERY);
        }
        for filed in self.editor_box.take() {
            let answer = match filed.request {
                Request::StartRenderQueue => match self.render_queue.render_all() {
                    Ok(n) => {
                        let text = format!(
                            "The agent started the render queue: {n} waiting{}",
                            if self.export.bar().is_some() {
                                ", after the current export"
                            } else {
                                ""
                            }
                        );
                        self.toast(text.clone(), false);
                        Answer::done(text)
                    }
                    Err(e) => Answer::refused(e),
                },
                Request::Open { dir, replace } => self.open_for_agent(ctx, &dir, replace),
            };
            self.editor_box.answer(&filed.id, &answer);
        }
    }

    pub(super) fn open_for_agent(
        &mut self,
        ctx: &egui::Context,
        dir: &std::path::Path,
        replace: bool,
    ) -> vodsmith_api::editor::Answer {
        use vodsmith_api::editor::Answer;
        let same = |a: &std::path::Path| vodsmith_core::io::same_dir(a, dir);
        if let Some(o) = self.open.as_ref() {
            if same(o.doc.dir()) {
                return Answer::done(format!("{} is already open", dir.display()));
            }
            if !replace {
                return Answer::refused(format!(
                    "the editor has {} open; ask the user first (replace: true switches)",
                    o.doc.dir().display()
                ));
            }
        }
        if self.close.is_open() || self.dialogs.open {
            return Answer::refused("the editor is showing a dialog; try again shortly");
        }
        if !vodsmith_core::io::ProjectPaths::new(dir)
            .project_file()
            .is_file()
        {
            return Answer::refused(format!("{} is not a VODsmith project", dir.display()));
        }
        self.leave_episode(ctx, Leave::Open(dir.to_path_buf()));
        match self.open.as_ref() {
            Some(o) if same(o.doc.dir()) => {
                self.toast(format!("The agent opened {}", dir.display()), false);
                Answer::done(format!("opened {}", dir.display()))
            }
            _ => Answer::refused(format!(
                "could not open {} (the editor shows why)",
                dir.display()
            )),
        }
    }

    /// Reads the agent files again, at most every 2 s.
    pub(super) fn read_agents(&mut self) {
        if self
            .agents
            .1
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        self.agents.0 = vodsmith_api::live::agents_dir()
            .map(|d| vodsmith_api::live::read_agents(&d))
            .unwrap_or_default();
        self.agents.1 = Some(Instant::now());
    }

    /// The top bar's Tasks chip: the open project's jobs (`"3 jobs ·
    /// 42 %"`) and the agent's background work, else `Tasks`.
    pub(super) fn jobs_chip(&self) -> Option<String> {
        let mine = self
            .open
            .as_ref()
            .and_then(|o| jobs_panel::chip_text(&o.jobs.statuses(), o.jobs.is_paused()));
        let agent = jobs_panel::agent_active(&self.agents.0)
            + vodsmith_api::preparer::global()
                .agent_work()
                .iter()
                .filter(|w| w.state == "running" || w.state == "waiting")
                .count();
        Some(match (mine, agent) {
            (Some(m), 0) => m,
            (Some(m), n) => format!("{m} · agent {n}"),
            (None, 0) => "Tasks".to_string(),
            (None, n) => format!("Tasks · agent {n}"),
        })
    }

    /// Edits that landed through the shared session (the API): the snapshot
    /// and engine are refreshed; tell the user what the agent did.
    pub(super) fn apply_external_edits(&mut self) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let changes = open.sync_external();
        if changes.is_empty() {
            return;
        }
        self.save = SaveState::Saved;
        self.poll();
        self.agent.record(&changes, Instant::now());
        for c in changes {
            let who = match c.author {
                vodsmith_core::model::Author::Agent => "Agent",
                vodsmith_core::model::Author::User => "Edit",
            };
            self.toast(format!("{who}: {}", c.summary), false);
        }
    }

    /// The agent pill's state and whether "Undo last agent group" applies;
    /// also runs a pending undo click (the shared session announces the
    /// change, so it reaches the UI like any other agent edit).
    pub(super) fn agent_state(&mut self, ctx: &egui::Context) -> vodsmith_api::AgentPresence {
        self.read_agents();
        // An agent connected to VODsmith, episode or not (its agent file).
        let from_files = if self.agents.0.is_empty() {
            vodsmith_api::AgentPresence::Disconnected
        } else {
            vodsmith_api::AgentPresence::Connected
        };
        let Some(open) = self.open.as_ref() else {
            self.agent.can_undo = false;
            ctx.request_repaint_after(Duration::from_secs(2));
            return from_files;
        };
        if self.agent.take_undo()
            && let Err(e) = open.doc.shared().undo_last_agent_group()
        {
            self.toast(e.to_string(), true);
        }
        let Some(open) = self.open.as_ref() else {
            return vodsmith_api::AgentPresence::Disconnected;
        };
        let presence = match open.doc.shared().agent_presence() {
            vodsmith_api::AgentPresence::Disconnected => from_files,
            p => p,
        };
        // Requests arrive without any UI event: keep looking while the pill
        // can change, and slowly otherwise.
        ctx.request_repaint_after(if presence == vodsmith_api::AgentPresence::Disconnected {
            Duration::from_secs(1)
        } else {
            Duration::from_millis(500)
        });
        self.agent.can_undo = open.doc.undo_step().is_some_and(|s| s.agent);
        presence
    }
}
