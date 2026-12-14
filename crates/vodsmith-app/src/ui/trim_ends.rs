//! "Trim dead ends" in the editor: the timeline button, the Edit
//! menu item and `E`.
//!
//! Finding the speech may need the Mic silence computed, so the click starts a
//! background run on the project's job queue (it shows in the Jobs window);
//! when the speech is known the plan is made against the project as it is
//! then and the app runs the one command it produced. A card with the summary
//! and an Undo button stays for a few seconds. While the button is hovered
//! the two ranges are previewed on the timeline from what is already cached.

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use egui::{Align2, RichText};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::Project;
use vodsmith_core::time::{Ns, Range};
use vodsmith_core::trimends::{AssetSpans, TrimEndsOptions, add_keeps, plan_trim_ends};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::settings::AnalysisSettings;
use vodsmith_media::sounds::{self, Sounds};
use vodsmith_media::speech::{self, TimelineSpeech};

use super::session::OpenProject;
use super::{theme, widgets};

/// How long the result card stays.
const CARD_SECS: u64 = 10;

/// What a frame of this UI asks the app to do.
#[derive(Default)]
pub struct Output {
    pub toasts: Vec<(String, bool)>,
    /// The edit to run (as the user) and its summary.
    pub run: Option<(EditCommand, String)>,
    /// The card's Undo button was clicked.
    pub undo: bool,
}

struct Found {
    dir: std::path::PathBuf,
    speech: TimelineSpeech,
}

pub struct TrimEndsUi {
    ctx: egui::Context,
    tx: Sender<Found>,
    rx: Receiver<Found>,
    /// The project a run is going for.
    running: Option<std::path::PathBuf>,
    /// The hover preview and the revision it was made for.
    preview: Option<(u64, Vec<Range>)>,
    card: Option<(String, Instant)>,
}

fn options(settings: &AnalysisSettings) -> TrimEndsOptions {
    TrimEndsOptions {
        lead_in: Ns::from_secs_f64(settings.trim_lead_in_secs),
        tail_out: Ns::from_secs_f64(settings.trim_tail_out_secs),
    }
}

/// The speech, plus the windows the learned sounds (the ding) keep: those
/// are not dead air either.
fn spans(found: &TimelineSpeech, db: &CacheDb, project: &Project) -> Vec<AssetSpans> {
    let mut out: Vec<AssetSpans> = found
        .assets
        .iter()
        .map(|s| AssetSpans {
            asset: s.asset,
            spans: s.spans.clone(),
        })
        .collect();
    add_keeps(
        &mut out,
        sounds::timeline_keeps(db, &Sounds::load_default(), project),
    );
    out
}

impl TrimEndsUi {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        TrimEndsUi {
            ctx,
            tx,
            rx,
            running: None,
            preview: None,
            card: None,
        }
    }

    /// A different project is open (or none): forget everything.
    pub fn reset(&mut self) {
        while self.rx.try_recv().is_ok() {}
        self.running = None;
        self.preview = None;
        self.card = None;
    }

    #[cfg(test)]
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    #[cfg(test)]
    pub fn card_text(&self) -> Option<&str> {
        self.card.as_ref().map(|(t, _)| t.as_str())
    }

    /// Starts finding the speech (the Mic silence is computed if missing).
    pub fn start(&mut self, rt: &tokio::runtime::Handle, open: &OpenProject, out: &mut Output) {
        if self.running.is_some() {
            return;
        }
        let project = open.doc.snapshot().clone();
        if project.clips.iter().all(|c| c.is_title()) {
            out.toasts
                .push(("Add a recording before trimming its ends".into(), false));
            return;
        }
        let settings = match AnalysisSettings::load(open.doc.paths()) {
            Ok(s) => s,
            Err(e) => {
                out.toasts
                    .push((format!("Cannot read analysis settings: {e}"), true));
                return;
            }
        };
        let (queue, db, paths) = (open.jobs.clone(), open.db.clone(), open.doc.paths().clone());
        let dir = open.doc.dir().to_path_buf();
        self.running = Some(dir.clone());
        self.card = None;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        rt.spawn(async move {
            let speech = speech::for_timeline(&queue, &db, &paths, &project, &settings).await;
            let _ = tx.send(Found { dir, speech });
            ctx.request_repaint();
        });
        out.toasts
            .push(("Looking for the first and last word\u{2026}".into(), false));
    }

    /// Per-frame work: a finished run becomes a command for the app.
    pub fn update(&mut self, open: Option<&OpenProject>, out: &mut Output) {
        while let Ok(found) = self.rx.try_recv() {
            if self.running.as_ref() != Some(&found.dir) {
                continue;
            }
            self.running = None;
            let Some(open) = open.filter(|o| o.doc.dir() == found.dir) else {
                continue;
            };
            let settings = AnalysisSettings::load(open.doc.paths()).unwrap_or_default();
            if found.speech.assets.is_empty() {
                let why = found
                    .speech
                    .problems
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ");
                out.toasts.push((
                    if why.is_empty() {
                        "No recording on the timeline has a Mic stream".into()
                    } else {
                        why
                    },
                    true,
                ));
                continue;
            }
            for p in &found.speech.problems {
                out.toasts.push((p.to_string(), false));
            }
            let project = open.doc.snapshot();
            match plan_trim_ends(
                project,
                &spans(&found.speech, &open.db, project),
                options(&settings),
            ) {
                Ok(plan) => {
                    let summary = plan.summary(false);
                    match plan.command {
                        Some(cmd) => out.run = Some((cmd, summary)),
                        None => out.toasts.push((summary, false)),
                    }
                }
                Err(e) => out.toasts.push((e.to_string(), false)),
            }
        }
    }

    /// The edit ran: show the card.
    pub fn done(&mut self, summary: String) {
        self.card = Some((summary, Instant::now() + Duration::from_secs(CARD_SECS)));
    }

    /// The ranges the button would remove, from cached speech only (nothing
    /// is computed while hovering). Empty when the speech is not known yet.
    pub fn preview(
        &mut self,
        project: &Project,
        db: &CacheDb,
        settings: &AnalysisSettings,
    ) -> Vec<Range> {
        if let Some((rev, v)) = &self.preview
            && *rev == project.revision
        {
            return v.clone();
        }
        let found = speech::cached_for_timeline(db, project, settings);
        let ranges = if found.assets.is_empty() {
            Vec::new()
        } else {
            plan_trim_ends(project, &spans(&found, db, project), options(settings))
                .map(|p| p.head.into_iter().chain(p.tail).collect())
                .unwrap_or_default()
        };
        self.preview = Some((project.revision, ranges.clone()));
        ranges
    }

    /// The summary card with its Undo button.
    pub fn show(&mut self, ctx: &egui::Context, out: &mut Output) {
        let Some((text, until)) = &self.card else {
            return;
        };
        if Instant::now() >= *until {
            self.card = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        let text = text.clone();
        let mut close = false;
        egui::Area::new(egui::Id::NULL.with("trim_ends_card"))
            .anchor(Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -80.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::SURFACE_2)
                    .stroke(egui::Stroke::new(1.0, theme::BORDER))
                    .corner_radius(theme::R_BUTTON)
                    .inner_margin(egui::Margin::same(theme::SP_10 as i8))
                    .show(ui, |ui| {
                        ui.set_max_width(420.0);
                        ui.label(RichText::new(&text).color(theme::TEXT));
                        ui.horizontal(|ui| {
                            if widgets::button(ui, "Undo").clicked() {
                                out.undo = true;
                                close = true;
                            }
                            if widgets::button(ui, "Dismiss").clicked() {
                                close = true;
                            }
                        });
                    });
            });
        if close {
            self.card = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::{Clip, ClipContent};
    use vodsmith_core::testutil::{GAME, V1, clip, project_with_assets, secs};
    use vodsmith_media::cache::{Artifact, ArtifactKind};
    use vodsmith_media::silence::SilenceResult;

    #[test]
    fn preview_comes_from_cached_speech_only_and_follows_the_revision() {
        let mut p = project_with_assets();
        p.clips.push(Clip {
            content: ClipContent::Media,
            ..clip(10, V1, Ns::ZERO, secs(30))
        });
        let asset = p.asset(GAME).unwrap().clone();
        let db = CacheDb::open_in_memory().unwrap();
        let settings = AnalysisSettings::default();
        let mut ui = TrimEndsUi::new(egui::Context::default());

        // Nothing cached: no preview, and nothing is computed.
        assert!(ui.preview(&p, &db, &settings).is_empty());

        // Silence 0-5 s and 20-30 s: the speech is 5-20 s.
        let sil = SilenceResult {
            window: Ns(50_000_000),
            ranges: vec![
                Range::new(Ns::ZERO, secs(5)),
                Range::new(secs(20), secs(30)),
            ],
            rms_db: vec![],
        };
        db.put_artifact(&Artifact::ready(
            &asset.cache_key,
            ArtifactKind::Silence,
            &settings.mic_params().hash(0),
            None,
            Some(sil.encode()),
        ))
        .unwrap();
        // Same revision: the empty answer is kept.
        assert!(ui.preview(&p, &db, &settings).is_empty());
        p.revision += 1;
        assert_eq!(
            ui.preview(&p, &db, &settings),
            vec![
                Range::new(Ns::ZERO, Ns(4_500_000_000)),
                Range::new(secs(21), secs(30))
            ]
        );
    }
}
