//! Top bar (48 px): app mark, project name, save state, agent pill, Shorts, Export.

use std::path::PathBuf;

use egui::{Align, Layout, Panel, RichText, Stroke, Ui};
use vodsmith_api::AgentPresence;

use super::episode::EpisodeBar;
use super::export::BarState;
use super::keymap::{Action, EditOp, MarkOp, ZoomOp};
use super::{theme, widgets};

/// Save state shown next to the project name.
#[derive(Clone, Debug, PartialEq)]
pub enum SaveState {
    /// Every command is durable when it returns.
    Saved,
    // Set by `VodsmithApp::edit` when persisting fails.
    Error(String),
}

/// A File menu choice.
#[derive(Clone, Debug, PartialEq)]
pub enum FileAction {
    New,
    Open,
    Recent(PathBuf),
    /// Close the open episode and show its series page (Ctrl+W, the
    /// Library button).
    CloseEpisode,
    /// Open another episode of the same series directly.
    SwitchEpisode(PathBuf),
    /// File > Settings…: the export folder and the library folder.
    Settings,
    /// File > Render queue….
    RenderQueue,
    /// File > YouTube uploads….
    Youtube,
    /// File > Quit (Ctrl+Q): the same path as the window close button.
    Quit,
}

/// What the Edit menu shows: the next undo/redo steps and whether edits
/// apply (a project is open).
#[derive(Default)]
pub struct EditMenu {
    pub enabled: bool,
    /// The selection is one styled text overlay.
    pub text_selected: bool,
    /// The open project is a series' outro project.
    pub outro_project: bool,
    /// `"Undo Split c12 ..."`, `None` = nothing to undo.
    pub undo: Option<String>,
    pub redo: Option<String>,
}

/// What the user picked in the top bar this frame.
#[derive(Default)]
pub struct Picked {
    pub file: Option<FileAction>,
    pub edit: Option<Action>,
    pub export: Option<ExportClick>,
    /// "Relink…" in the offline banner was clicked.
    pub relink: bool,
    /// The breadcrumb's rect (where the Episode panel goes) and whether it
    /// was clicked.
    pub crumb: Option<(egui::Rect, bool)>,
    /// The Jobs chip was clicked.
    pub jobs: bool,
    /// The agent pill was clicked.
    pub agent: bool,
    /// The Shorts button was clicked.
    pub shorts: bool,
    /// The render queue chip was clicked.
    pub queue: bool,
    /// An Analyze menu item.
    pub analysis: Option<super::analysis::Request>,
    /// What was clicked in the update notice.
    pub update: Option<UpdateClick>,
}

/// A click in the update notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateClick {
    /// Restart into the installed update (through the quit path).
    Restart,
    /// Open the release notes in the browser.
    Notes,
    /// Clear a failure notice.
    Dismiss,
}

/// What the Export control asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportClick {
    /// Open the export dialog.
    Open,
    /// Cancel the running export.
    Cancel,
}

/// The project format next to its name, e.g. `2560x1440 @ 59.94 fps`.
pub fn format_text(s: &vodsmith_core::model::ProjectSettings) -> String {
    let fps = f64::from(s.fps.num) / f64::from(s.fps.den);
    let fps = format!("{fps:.2}");
    let fps = fps.trim_end_matches('0').trim_end_matches('.');
    format!("{}x{} @ {fps} fps", s.width, s.height)
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    project_name: Option<&str>,
    format: Option<&str>,
    save: &SaveState,
    recents: &[PathBuf],
    edit: &EditMenu,
    export: Option<&BarState>,
    agent: AgentPresence,
    offline: usize,
    episode: &EpisodeBar,
    jobs: Option<&str>,
    queue: Option<&str>,
    analysis: &super::analysis::View,
    update: Option<&super::updater::Notice>,
) -> Picked {
    let mut picked = Picked::default();
    Panel::top("topbar")
        .exact_size(theme::TOP_BAR_H)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(theme::HEADER)
                .inner_margin(egui::Margin::symmetric(theme::SP_16 as i8, 0))
                .stroke(Stroke::new(1.0, theme::BORDER)),
        )
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(
                    RichText::new("VODsmith")
                        .text_style(theme::heading_style())
                        .color(theme::ACCENT),
                );
                ui.add_space(theme::SP_8);
                picked.file = file_menu(ui, recents, project_name.is_some(), episode);
                picked.edit = edit_menu(ui, edit).or(view_menu(ui, edit.enabled));
                picked.analysis = analyze_menu(ui, analysis);
                ui.add_space(theme::SP_8);
                if let Some(name) = project_name {
                    // Back to the series page, and where we are.
                    if widgets::button(ui, "Library").clicked() {
                        picked.file = Some(FileAction::CloseEpisode);
                    }
                    picked.crumb = Some(breadcrumb(ui, name, episode));
                    if let Some(format) = format {
                        ui.label(RichText::new(format).color(theme::TEXT_MUTED));
                    }
                    match save {
                        SaveState::Saved => {
                            ui.label(RichText::new("Saved").color(theme::TEXT_MUTED));
                        }
                        SaveState::Error(e) => {
                            ui.label(
                                RichText::new(format!("Not saved: {e}")).color(theme::EV_DEATH),
                            );
                        }
                    }
                    // Originals that moved. Editing goes on from proxies.
                    if offline > 0 {
                        ui.label(
                            RichText::new(super::relink::banner_text(offline))
                                .color(theme::EV_LEVEL),
                        );
                        picked.relink = widgets::button(ui, "Relink…").clicked();
                    }
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    picked.export = export_control(ui, project_name.is_some(), export);
                    // The Shorts panel.
                    let has_project = project_name.is_some();
                    picked.shorts = ui
                        .add_enabled_ui(has_project, |ui| widgets::button(ui, "Shorts"))
                        .inner
                        .clicked();
                    picked.agent = agent_pill(ui, agent);
                    // Unfinished background jobs, e.g. "3 jobs · 42 %".
                    if let Some(text) = jobs {
                        picked.jobs = widgets::button(ui, text).clicked();
                    }
                    // The render queue, e.g. "Render queue: 2 waiting".
                    if let Some(text) = queue {
                        picked.queue = widgets::button(ui, text).clicked();
                    }
                    if let Some(n) = update {
                        picked.update = update_notice(ui, n);
                    }
                });
            });
        });
    picked
}

/// The Export button, or while a render runs its progress and Cancel.
/// Laid out right to left, so Cancel comes first.
fn export_control(
    ui: &mut Ui,
    has_project: bool,
    running: Option<&BarState>,
) -> Option<ExportClick> {
    let Some(bar) = running else {
        let resp = ui.add_enabled_ui(has_project, |ui| {
            widgets::primary_button(ui, "Export", theme::BUTTON_H_PRIMARY)
        });
        return resp.inner.clicked().then_some(ExportClick::Open);
    };
    let cancel = widgets::button(ui, "Cancel").clicked();
    ui.add(
        egui::ProgressBar::new(bar.fraction)
            .desired_width(180.0)
            .text(bar.label.as_str()),
    );
    cancel.then_some(ExportClick::Cancel)
}

/// Edit menu: undo and redo with the step's summary, then
/// the timeline operations.
fn edit_menu(ui: &mut Ui, m: &EditMenu) -> Option<Action> {
    let mut action = None;
    ui.menu_button("Edit", |ui| {
        let item = |ui: &mut Ui, text: &str, shortcut: &str, on: bool| {
            ui.add_enabled(on, egui::Button::new(text).shortcut_text(shortcut))
                .clicked()
        };
        if item(
            ui,
            m.undo.as_deref().unwrap_or("Undo"),
            "Ctrl+Z",
            m.undo.is_some(),
        ) {
            action = Some(Action::Undo);
        }
        if item(
            ui,
            m.redo.as_deref().unwrap_or("Redo"),
            "Ctrl+Shift+Z",
            m.redo.is_some(),
        ) {
            action = Some(Action::Redo);
        }
        ui.separator();
        for op in [
            EditOp::Split,
            EditOp::RippleDelete,
            EditOp::Lift,
            EditOp::Duplicate,
            EditOp::Link,
            EditOp::Unlink,
            EditOp::UnlinkAll,
            EditOp::AddMarker,
            EditOp::AddChapter,
            EditOp::AddTitle,
        ] {
            if item(ui, op.label(), op.shortcut(), m.enabled) {
                action = Some(Action::Edit(op));
            }
        }
        ui.separator();
        // In / Out marks: the keys alone were the only way to clear them.
        for op in MarkOp::MENU {
            if item(ui, op.label(), op.shortcut(), m.enabled) {
                action = Some(Action::Mark(op));
            }
        }
        ui.separator();
        if item(ui, "Trim dead ends", "E", m.enabled) {
            action = Some(Action::TrimEnds);
        }
        if ui.button("Audio gain presets\u{2026}").clicked() {
            action = Some(Action::GainPresets);
        }
        if ui
            .add_enabled(m.enabled, egui::Button::new("Add image overlay\u{2026}"))
            .clicked()
        {
            action = Some(Action::AddOverlay);
        }
        // Text, the credit roll and the outro (P14): a submenu, so the Edit
        // menu stays short enough for a small window.
        ui.add_enabled_ui(m.enabled, |ui| {
            ui.menu_button("Text and outro", |ui| {
                if ui.button("Add text\u{2026}").clicked() {
                    action = Some(Action::AddText);
                }
                if ui
                    .add_enabled(m.text_selected, egui::Button::new("Edit text\u{2026}"))
                    .clicked()
                {
                    action = Some(Action::EditText);
                }
                if ui.button("Credit roll from members\u{2026}").clicked() {
                    action = Some(Action::CreditRoll);
                }
                if ui
                    .add_enabled(
                        m.outro_project,
                        egui::Button::new("Render and use as the outro\u{2026}"),
                    )
                    .on_disabled_hover_text("Open the Outro project (library page)")
                    .clicked()
                {
                    action = Some(Action::RenderOutro);
                }
                // The Episode panel's Outro toggle does the same; this is
                // where an editor looks for it.
                if ui
                    .button("Append outro to end of video")
                    .on_hover_text("The series' outro clip, after the last clip")
                    .clicked()
                {
                    action = Some(Action::AppendOutro);
                }
            });
        });
        if action.is_some() {
            ui.close();
        }
    });
    action
}

/// View menu: the timeline zoom operations with their shortcuts.
fn view_menu(ui: &mut Ui, enabled: bool) -> Option<Action> {
    let mut action = None;
    ui.menu_button("View", |ui| {
        for op in [ZoomOp::In, ZoomOp::Out, ZoomOp::Fit, ZoomOp::Selection] {
            let item = egui::Button::new(op.label()).shortcut_text(op.shortcut());
            if ui.add_enabled(enabled, item).clicked() {
                action = Some(Action::Zoom(op));
                ui.close();
            }
        }
    });
    action
}

/// Analyze menu: transcription and the other analyses, each with
/// its state on the right.
fn analyze_menu(ui: &mut Ui, view: &super::analysis::View) -> Option<super::analysis::Request> {
    use super::analysis::{Analysis, Request, RunState};
    let mut picked = None;
    ui.menu_button("Analyze", |ui| {
        for a in Analysis::ALL {
            let state = view.state(a).cloned();
            let (text, on) = match &state {
                Some(s) => (
                    s.text(),
                    view.enabled && !matches!(s, RunState::Unavailable(_)),
                ),
                None => (String::new(), false),
            };
            let item = egui::Button::new(a.menu_label()).shortcut_text(text);
            let resp = ui.add_enabled(on, item);
            let resp = match &state {
                Some(RunState::Failed(m)) => resp.on_hover_text(m),
                Some(RunState::Unavailable(m)) if a == Analysis::Transcript => {
                    resp.on_disabled_hover_text(m)
                }
                _ => resp,
            };
            if resp.clicked() {
                picked = Some(Request::Run(a));
            }
        }
        ui.separator();
        if ui
            .add_enabled(view.enabled, egui::Button::new("Run all analysis"))
            .clicked()
        {
            picked = Some(Request::RunAll);
        }
        if ui
            .add_enabled(view.enabled, egui::Button::new("Analysis settings\u{2026}"))
            .clicked()
        {
            picked = Some(Request::Settings);
        }
        if picked.is_some() {
            ui.close();
        }
    });
    picked
}

/// Room kept free for the controls right of the breadcrumb.
const CRUMB_RESERVE: f32 = 620.0;
const CRUMB_MIN_W: f32 = 120.0;

/// `text` cut with a trailing `…` so it is at most `max_w` wide.
fn truncate_to_width(ui: &Ui, text: &str, font: &egui::FontId, max_w: f32) -> String {
    let width = |s: &str| {
        ui.fonts_mut(|f| {
            f.layout_no_wrap(s.to_string(), font.clone(), egui::Color32::WHITE)
                .size()
                .x
        })
    };
    if width(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cut: String = chars[..mid].iter().collect::<String>() + "…";
        if width(cut.trim_end_matches(' ')) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let head: String = chars[..lo].iter().collect();
    format!("{}…", head.trim_end())
}

/// The series logo and `Series › #35 Title` as one flat button that opens
/// the Episode panel. Returns its rect and whether it was clicked.
fn breadcrumb(ui: &mut Ui, project_name: &str, episode: &EpisodeBar) -> (egui::Rect, bool) {
    if let Some(logo) = &episode.logo {
        ui.add(
            egui::Image::new(logo)
                .max_height(28.0)
                .max_width(64.0)
                .alt_text("Series logo"),
        );
    }
    let full = if episode.crumb.is_empty() {
        project_name
    } else {
        episode.crumb.as_str()
    };
    // Leave room for the right-hand controls (Jobs, agent, Shorts, Export).
    let max_w = (ui.available_width() - CRUMB_RESERVE).max(CRUMB_MIN_W);
    let font = theme::heading_style().resolve(ui.style());
    let text = truncate_to_width(ui, full, &font, max_w);
    let truncated = text != full;
    let r = ui
        .add(
            egui::Button::new(RichText::new(text).text_style(theme::heading_style()))
                .frame(false)
                .min_size(egui::vec2(0.0, theme::BUTTON_H)),
        )
        .on_hover_text(if truncated {
            format!("{full}\nEpisode details")
        } else {
            "Episode details".to_string()
        })
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    (r.rect, r.clicked())
}

fn file_menu(
    ui: &mut Ui,
    recents: &[PathBuf],
    has_project: bool,
    episode: &EpisodeBar,
) -> Option<FileAction> {
    let mut action = None;
    ui.menu_button("File", |ui| {
        if ui.button("New project...").clicked() {
            action = Some(FileAction::New);
        }
        if ui.button("Open project...").clicked() {
            action = Some(FileAction::Open);
        }
        ui.separator();
        if ui
            .add_enabled(
                has_project,
                egui::Button::new("Close episode").shortcut_text("Ctrl+W"),
            )
            .clicked()
        {
            action = Some(FileAction::CloseEpisode);
        }
        ui.add_enabled_ui(episode.switch.len() > 1, |ui| {
            ui.menu_button("Switch episode", |ui| {
                for item in &episode.switch {
                    let mut button = match &item.cover {
                        Some(t) => egui::Button::image_and_text(
                            egui::Image::new(t).fit_to_exact_size(egui::vec2(48.0, 27.0)),
                            item.label.as_str(),
                        ),
                        None => egui::Button::new(item.label.as_str()),
                    };
                    if item.current {
                        button = button.selected(true);
                    }
                    if ui.add_enabled(!item.current, button).clicked() {
                        action = Some(FileAction::SwitchEpisode(item.dir.clone()));
                    }
                }
            });
        });
        ui.separator();
        ui.add_enabled_ui(!recents.is_empty(), |ui| {
            ui.menu_button("Recent projects", |ui| {
                for r in recents {
                    let label = r.display().to_string();
                    if ui.button(label).clicked() {
                        action = Some(FileAction::Recent(r.clone()));
                    }
                }
            });
        });
        ui.separator();
        if ui.button("Render queue\u{2026}").clicked() {
            action = Some(FileAction::RenderQueue);
        }
        if ui.button("YouTube uploads\u{2026}").clicked() {
            action = Some(FileAction::Youtube);
        }
        if ui.button("Settings\u{2026}").clicked() {
            action = Some(FileAction::Settings);
        }
        ui.separator();
        if ui
            .add(egui::Button::new("Quit").shortcut_text("Ctrl+Q"))
            .clicked()
        {
            action = Some(FileAction::Quit);
        }
        if action.is_some() {
            ui.close();
        }
    });
    action
}

/// The update notice, laid out right to left: "VODsmith 0.2.0 is ready:
/// Restart  Release notes", a download's progress, or a quiet failure
/// (the error is its tooltip; a click clears it).
fn update_notice(ui: &mut Ui, notice: &super::updater::Notice) -> Option<UpdateClick> {
    use super::updater::Notice;
    match notice {
        Notice::Ready { version, notes_url } => {
            let notes = ui.link("Release notes").on_hover_text(notes_url.as_str());
            let restart = widgets::button(ui, "Restart")
                .on_hover_text("Quit and start the new version (asks first if jobs are running)");
            ui.label(RichText::new(format!("VODsmith {version} is ready:")).color(theme::TEXT));
            if restart.clicked() {
                Some(UpdateClick::Restart)
            } else {
                notes.clicked().then_some(UpdateClick::Notes)
            }
        }
        Notice::Downloading(text) => {
            ui.label(RichText::new(text).color(theme::TEXT_MUTED));
            None
        }
        Notice::Failed(e) => {
            let r = ui
                .add(
                    egui::Label::new(RichText::new("Update failed").color(theme::TEXT_MUTED))
                        .sense(egui::Sense::click()),
                )
                .on_hover_text(format!("{e}\n\nClick to dismiss; it tries again tomorrow."));
            r.clicked().then_some(UpdateClick::Dismiss)
        }
    }
}

/// The pill's text for a connection state.
fn agent_label(state: AgentPresence) -> &'static str {
    match state {
        AgentPresence::Disconnected => "Agent: not connected",
        AgentPresence::Connected => "Agent: connected",
        AgentPresence::Working => "Agent: working",
    }
}

/// Agent connection pill: hollow dot = disconnected, filled green =
/// connected, filled accent = working (a request in the last 2 s). The text
/// always says the state, so it is never color alone.
fn agent_pill(ui: &mut Ui, state: AgentPresence) -> bool {
    let (dot, text_color) = match state {
        AgentPresence::Disconnected => (None, theme::TEXT_MUTED),
        AgentPresence::Connected => (Some(theme::EV_LOOT), theme::TEXT),
        AgentPresence::Working => (Some(theme::ACCENT), theme::TEXT),
    };
    let pill = egui::Frame::new()
        .fill(theme::SURFACE_2)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(theme::R_BUTTON)
        .inner_margin(egui::Margin::symmetric(
            theme::SP_10 as i8,
            theme::SP_4 as i8,
        ))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                match dot {
                    Some(c) => ui.painter().circle_filled(rect.center(), 4.0, c),
                    None => ui.painter().circle_stroke(
                        rect.center(),
                        3.5,
                        Stroke::new(1.5, theme::TEXT_MUTED),
                    ),
                };
                ui.add(
                    egui::Label::new(RichText::new(agent_label(state)).color(text_color))
                        .selectable(false),
                );
            });
        });
    // The pill opens the "Connect an agent" dialog.
    let resp = ui
        .interact(
            pill.response.rect,
            ui.make_persistent_id("agent_pill"),
            egui::Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(super::agent::PILL_TOOLTIP);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_text_shows_size_and_fps() {
        use vodsmith_core::model::ProjectSettings;
        use vodsmith_core::time::FrameRate;
        let s = ProjectSettings::new(FrameRate::new(60000, 1001), 2560, 1440);
        assert_eq!(format_text(&s), "2560x1440 @ 59.94 fps");
        let s = ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080);
        assert_eq!(format_text(&s), "1920x1080 @ 60 fps");
    }

    #[test]
    fn pill_text_names_every_state() {
        assert_eq!(
            agent_label(AgentPresence::Disconnected),
            "Agent: not connected"
        );
        assert_eq!(agent_label(AgentPresence::Connected), "Agent: connected");
        assert_eq!(agent_label(AgentPresence::Working), "Agent: working");
    }
}
