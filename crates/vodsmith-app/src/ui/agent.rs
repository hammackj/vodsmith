//! Agent activity: the feed of what the agent changed, with a button
//! to undo its last group. The connection pill lives in `topbar`; the
//! rough-cut card is `cuts`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egui::{Align2, CollapsingHeader, RichText, Ui, Vec2};
use std::path::Path;
use vodsmith_api::{AgentPresence, Change};
use vodsmith_core::model::{Author, ClipId, Project};

use super::timeline::Selection;
use super::{theme, widgets};

/// Entries kept in the feed.
const MAX_ENTRIES: usize = 50;

struct Entry {
    summary: String,
    at: Instant,
    /// Clips the change added or modified.
    clips: Vec<ClipId>,
}

#[derive(Default)]
pub struct AgentUi {
    /// The top undo step is the agent's (decision Q6); set each frame.
    pub can_undo: bool,
    feed: VecDeque<Entry>,
    undo_requested: bool,
    /// The "Connect an agent" dialog.
    connect_open: bool,
    /// The vodsmith binary the connect commands name; `None`: not found.
    exe: Option<std::path::PathBuf>,
}

/// `s` as one shell word: bare when it is plain, else single-quoted.
fn shell_word(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+=:@%,".contains(c));
    if plain {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The Claude Code command that registers this binary as the `vodsmith` MCP
/// server. It follows the episode open in the editor, so it names no project.
pub fn claude_code_command(exe: &Path) -> String {
    format!(
        "claude mcp add vodsmith -- {} mcp",
        shell_word(&exe.to_string_lossy())
    )
}

/// The `claude_desktop_config.json` entry for the same server.
pub fn claude_desktop_json(exe: &Path) -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "mcpServers": {
            "vodsmith": { "command": exe.to_string_lossy(), "args": ["mcp"] }
        }
    }))
    .unwrap_or_default()
}

/// The pill's hover text.
pub const PILL_TOOLTIP: &str = "Click to connect an agent";

fn presence_text(p: AgentPresence) -> &'static str {
    match p {
        AgentPresence::Disconnected => "No agent is connected",
        AgentPresence::Connected => "An agent is connected",
        AgentPresence::Working => "An agent is working",
    }
}

/// `"just now"`, `"12 s ago"`, `"3 min ago"`, `"2 h ago"`.
fn age_text(age: Duration) -> String {
    match age.as_secs() {
        0..=4 => "just now".into(),
        s @ 5..=59 => format!("{s} s ago"),
        s @ 60..=3599 => format!("{} min ago", s / 60),
        s => format!("{} h ago", s / 3600),
    }
}

/// The program an agent should run: the `.AppImage` file when this is the
/// AppImage (the binary inside it lives in a mount that changes every
/// launch), else this binary.
pub fn command_path() -> Option<std::path::PathBuf> {
    vodsmith_api::update::appimage_path().or_else(|| std::env::current_exe().ok())
}

impl AgentUi {
    /// Adds the agent-authored changes to the feed (newest first).
    pub fn record(&mut self, changes: &[Change], now: Instant) {
        for c in changes.iter().filter(|c| c.author == Author::Agent) {
            let clips = c
                .diff
                .clips
                .added
                .iter()
                .map(|k| k.id)
                .chain(c.diff.clips.changed.iter().map(|k| k.after.id))
                .collect();
            let summary = c.summary.lines().next().unwrap_or_default().to_string();
            self.feed.push_front(Entry {
                summary,
                at: now,
                clips,
            });
        }
        self.feed.truncate(MAX_ENTRIES);
    }

    /// The agent pill was clicked.
    pub fn open_connect(&mut self) {
        self.connect_open = true;
        if self.exe.is_none() {
            self.exe = command_path();
        }
    }

    #[cfg(test)]
    pub fn connect_dialog_open(&self) -> bool {
        self.connect_open
    }

    /// The "Connect an agent" dialog: how to register VODsmith with Claude Code
    /// and Claude Desktop, who is connected, and the last agent action.
    pub fn connect_dialog(&mut self, ctx: &egui::Context, presence: AgentPresence) {
        if !self.connect_open {
            return;
        }
        let exe = self.exe.clone().unwrap_or_else(|| "vodsmith".into());
        let mut open = true;
        let mut copy = None;
        let can_undo = self.can_undo;
        let last = self
            .feed
            .front()
            .map(|e| format!("{}  \u{b7}  {}", e.summary, age_text(e.at.elapsed())));
        let mut undo = false;
        egui::Window::new("Connect an agent")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_min_width(520.0);
                ui.label(
                    "An agent edits the episode that is open in this window, \
                     and follows you when you switch episodes.",
                );
                ui.add_space(theme::SP_8);
                ui.label(RichText::new("Claude Code").strong());
                let cmd = claude_code_command(&exe);
                ui.add(egui::Label::new(RichText::new(&cmd).monospace()).wrap());
                if widgets::button(ui, "Copy command").clicked() {
                    copy = Some(cmd);
                }
                ui.add_space(theme::SP_8);
                ui.label(RichText::new("Claude Desktop (claude_desktop_config.json)").strong());
                let json = claude_desktop_json(&exe);
                ui.add(egui::Label::new(RichText::new(&json).monospace()).wrap());
                if widgets::button(ui, "Copy JSON").clicked() {
                    copy = Some(json);
                }
                ui.add_space(theme::SP_8);
                ui.separator();
                ui.label(RichText::new("Status").strong());
                ui.label(presence_text(presence));
                match &last {
                    Some(l) => ui.label(format!("Last agent action: {l}")),
                    None => {
                        ui.label(RichText::new("No agent changes yet").color(theme::TEXT_MUTED))
                    }
                };
                undo = ui
                    .add_enabled_ui(can_undo, |ui| {
                        widgets::button(ui, "Undo last agent change").clicked()
                    })
                    .inner;
            });
        if let Some(text) = copy {
            ctx.copy_text(text);
        }
        self.undo_requested |= undo;
        self.connect_open = open;
    }

    /// The "Undo last agent group" click since the last call.
    pub fn take_undo(&mut self) -> bool {
        std::mem::take(&mut self.undo_requested)
    }

    /// The collapsible feed.
    pub fn show(&mut self, ui: &mut Ui, project: Option<&Project>, sel: &mut Selection) {
        let can_undo = self.can_undo;
        let now = Instant::now();
        CollapsingHeader::new(
            RichText::new(format!("AGENT ACTIVITY ({})", self.feed.len()))
                .text_style(theme::label_style())
                .color(theme::TEXT_MUTED),
        )
        .id_salt("agent_activity")
        .default_open(true)
        .show(ui, |ui| {
            let btn = ui
                .add_enabled_ui(can_undo, |ui| widgets::button(ui, "Undo last agent group"))
                .inner;
            if btn
                .on_hover_text("Available while the last step on the undo stack is the agent's")
                .clicked()
            {
                self.undo_requested = true;
            }
            ui.add_space(theme::SP_4);
            if self.feed.is_empty() {
                ui.label(RichText::new("No agent changes yet").color(theme::TEXT_MUTED));
                return;
            }
            egui::ScrollArea::vertical()
                .max_height(84.0)
                .id_salt("agent_feed")
                .show(ui, |ui| {
                    for e in &self.feed {
                        let text = format!("{}  \u{b7}  {}", e.summary, age_text(now - e.at));
                        let hit = ui
                            .add(
                                egui::Label::new(text)
                                    .truncate()
                                    .sense(egui::Sense::click()),
                            )
                            .on_hover_text(&e.summary);
                        if hit.clicked()
                            && let Some(p) = project
                        {
                            select_clips(sel, p, &e.clips);
                        }
                    }
                });
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        });
    }
}

/// Selects the clips among `ids` that still exist (with their linked ones).
fn select_clips(sel: &mut Selection, project: &Project, ids: &[ClipId]) {
    let mut first = true;
    for id in ids {
        if project.clip(*id).is_some() {
            sel.select_clip(project, *id, !first);
            first = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::diff::diff;
    use vodsmith_core::testutil::{V1, clip, project_with_assets, secs};

    fn change(author: Author, with_clip: bool) -> Change {
        let before = project_with_assets();
        let mut after = before.clone();
        if with_clip {
            after.clips.push(clip(100, V1, secs(0), secs(5)));
        }
        let d = diff(&before, &after);
        Change {
            revision: 1,
            author,
            summary: d.summary(),
            diff: d,
        }
    }

    #[test]
    fn feed_keeps_only_agent_changes_newest_first_and_capped() {
        let mut ui = AgentUi::default();
        let now = Instant::now();
        ui.record(
            &[change(Author::User, true), change(Author::Agent, true)],
            now,
        );
        assert_eq!(ui.feed.len(), 1);
        assert_eq!(ui.feed[0].clips, vec![ClipId(100)]);
        assert!(!ui.feed[0].summary.contains('\n'));
        for _ in 0..60 {
            ui.record(&[change(Author::Agent, false)], now);
        }
        assert_eq!(ui.feed.len(), MAX_ENTRIES);
        assert!(ui.feed[0].clips.is_empty());
    }

    #[test]
    fn undo_request_is_taken_once() {
        let mut ui = AgentUi {
            undo_requested: true,
            ..Default::default()
        };
        assert!(ui.take_undo());
        assert!(!ui.take_undo());
    }

    #[test]
    fn selecting_skips_vanished_clips() {
        let mut p = project_with_assets();
        p.clips.push(clip(100, V1, secs(0), secs(5)));
        let mut sel = Selection::default();
        select_clips(&mut sel, &p, &[ClipId(999), ClipId(100)]);
        assert!(sel.contains(ClipId(100)));
        assert_eq!(sel.clips.len(), 1);
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(age_text(Duration::from_secs(1)), "just now");
        assert_eq!(age_text(Duration::from_secs(30)), "30 s ago");
        assert_eq!(age_text(Duration::from_secs(150)), "2 min ago");
        assert_eq!(age_text(Duration::from_secs(7300)), "2 h ago");
    }
}
