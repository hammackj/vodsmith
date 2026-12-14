//! Transcript keywords in the editor: where they are said (worked
//! out in the background whenever the project, its transcripts or the lists
//! change; the timeline's Keywords lane shows them) and the Keywords window,
//! opened from the Transcript panel: the global list and the series' list,
//! suggestions from the transcript, and chapters at the keywords.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use egui::{Context, Id, RichText, vec2};
use vodsmith_core::captions::Caption;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::MarkerKind;
use vodsmith_core::time::Ns;
use vodsmith_media::keywords::{self, KeywordHit, Suggestion};
use vodsmith_media::series::SeriesList;

use super::session::OpenProject;
use super::{theme, widgets};

/// When the hits were worked out: the project folder and revision, the
/// transcripts' generation, the lists' generation and how many sound scans
/// have finished.
type Key = (PathBuf, u64, u64, u64, usize);

struct Computed {
    key: Key,
    hits: Vec<KeywordHit>,
    captions: Vec<Caption>,
}

#[derive(Default)]
pub struct KeywordsUi {
    key: Option<Key>,
    rx: Option<Receiver<Computed>>,
    /// Where the keywords are said; the timeline lane shows these.
    pub hits: Arc<Vec<KeywordHit>>,
    captions: Arc<Vec<Caption>>,
    /// Bumped when a list changes.
    lists_gen: u64,
    open: bool,
    input: String,
    global: Vec<String>,
    /// The open episode's series: id, name and its list.
    series: Option<(String, String, Vec<String>)>,
    suggestions: Vec<Suggestion>,
    note: Option<(String, bool)>,
}

/// What the window wants the app to do.
#[derive(Default)]
pub struct Out {
    /// Chapters at the keywords (one undo step).
    pub edit: Option<EditCommand>,
    pub toasts: Vec<(String, bool)>,
}

/// The learned sounds (dings) found in the project's recordings, as tags
/// for the Keywords lane: the sound's label where it starts.
fn sound_tags(
    project: &vodsmith_core::model::Project,
    db: &vodsmith_media::cache::CacheDb,
) -> Vec<KeywordHit> {
    let sounds = vodsmith_media::sounds::Sounds::load_default();
    if sounds.cues.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for a in &project.assets {
        for (cue, h) in crate::rough::sound_hits(db, &sounds, a) {
            for t in project.source_to_timeline(a.id, h.at) {
                out.push(KeywordHit {
                    keyword: cue.label.clone(),
                    range: vodsmith_core::time::Range::new(t, Ns(t.0 + 1_000_000_000)),
                    said: format!("sound, {:.0}% match", h.score * 100.0),
                });
            }
        }
    }
    out
}

impl KeywordsUi {
    pub fn open_window(&mut self) {
        self.open = true;
        self.note = None;
        self.suggestions.clear();
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Per frame: works the hits out again when something they depend on
    /// changed (`transcripts`: the transcript panel's generation).
    pub fn update(&mut self, ctx: &Context, open: Option<&OpenProject>, transcripts: u64) {
        let Some(open) = open else {
            if self.key.is_some() {
                *self = KeywordsUi {
                    lists_gen: self.lists_gen,
                    ..KeywordsUi::default()
                };
            }
            return;
        };
        if let Some(rx) = &self.rx
            && let Ok(done) = rx.try_recv()
        {
            self.rx = None;
            self.hits = Arc::new(done.hits);
            self.captions = Arc::new(done.captions);
            self.key = Some(done.key);
            ctx.request_repaint();
        }
        let project = open.doc.snapshot().clone();
        let dir = open.doc.dir().to_path_buf();
        let scans = open
            .jobs
            .statuses()
            .iter()
            .filter(|s| {
                s.kind == vodsmith_media::jobs::JobKind::Sounds
                    && s.state == vodsmith_media::jobs::JobState::Done
            })
            .count();
        let key: Key = (
            dir.clone(),
            project.revision,
            transcripts,
            self.lists_gen,
            scans,
        );
        if self.rx.is_some() || self.key.as_ref() == Some(&key) {
            return;
        }
        // Mark it as asked for, so a failure is not retried every frame.
        self.key = Some(key.clone());
        let db = open.db.clone();
        let (tx, rx) = channel();
        self.rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let list =
                vodsmith_media::library::keywords_for(&dir, project.metadata.series.as_deref());
            let captions = keywords::timeline_captions(&project, &db).unwrap_or_default();
            let mut hits = keywords::find_hits(&captions, &list);
            hits.extend(sound_tags(&project, &db));
            hits.sort_by_key(|h| h.range.start);
            let _ = tx.send(Computed {
                key,
                hits,
                captions,
            });
            ctx.request_repaint();
        });
    }

    /// Reads the lists for the window.
    fn load_lists(&mut self, dir: &std::path::Path, series: Option<&str>) {
        self.global = vodsmith_media::library::global_keywords();
        self.series = series.and_then(|id| {
            let list = SeriesList::for_project(dir).ok()?;
            let s = list.get(id)?;
            Some((s.id.clone(), s.name.clone(), s.keywords.clone()))
        });
    }

    fn save_global(&mut self, list: Vec<String>) {
        match vodsmith_media::library::set_global_keywords(&list) {
            Ok(l) => {
                self.global = l;
                self.lists_gen += 1;
            }
            Err(e) => self.note = Some((e.to_string(), true)),
        }
    }

    fn save_series(&mut self, dir: &std::path::Path, list: Vec<String>) {
        let Some((id, _, _)) = self.series.clone() else {
            return;
        };
        let list = keywords::merged([&list[..]]);
        let saved = SeriesList::for_project(dir)
            .and_then(|mut l| l.edit(&id, |s| s.keywords = list.clone()));
        match saved {
            Ok(()) => {
                if let Some(s) = &mut self.series {
                    s.2 = list;
                }
                self.lists_gen += 1;
            }
            Err(e) => self.note = Some((e.to_string(), true)),
        }
    }

    /// The window, while open.
    pub fn show(&mut self, ctx: &Context, open: Option<&OpenProject>) -> Out {
        let mut out = Out::default();
        if !self.open {
            return out;
        }
        let Some(open) = open else {
            self.open = false;
            return out;
        };
        let project = open.doc.snapshot().clone();
        let dir = open.doc.dir().to_path_buf();
        self.load_lists(&dir, project.metadata.series.as_deref());
        let counts = |k: &str| self.hits.iter().filter(|h| h.keyword == k).count();
        let mut remove_global = None;
        let mut remove_series = None;
        let (mut add_global, mut add_series) = (None, None);
        let mut suggest = false;
        let mut chapters = false;
        let mut window_open = true;
        egui::Window::new("Keywords")
            .id(Id::NULL.with("keywords_window"))
            .open(&mut window_open)
            .collapsible(false)
            .default_width(420.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "Words and phrases tagged on the timeline where they are said. They \
                         also count for the shorts finder.",
                    )
                    .color(theme::TEXT_MUTED)
                    .size(theme::LABEL_PX),
                );
                ui.add_space(theme::SP_6);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.input)
                            .hint_text("word or phrase")
                            .desired_width(180.0),
                    );
                    let text = self.input.trim().to_string();
                    let ok = !text.is_empty();
                    if self.series.is_some()
                        && ui
                            .add_enabled(ok, egui::Button::new("Add to this series"))
                            .clicked()
                    {
                        add_series = Some(text.clone());
                    }
                    if ui
                        .add_enabled(ok, egui::Button::new("Add to all videos"))
                        .clicked()
                    {
                        add_global = Some(text);
                    }
                });
                ui.add_space(theme::SP_8);
                let chips = |ui: &mut egui::Ui, list: &[String], remove: &mut Option<String>| {
                    if list.is_empty() {
                        ui.label(RichText::new("None yet.").color(theme::TEXT_MUTED));
                    }
                    ui.horizontal_wrapped(|ui| {
                        for k in list {
                            let n = counts(k);
                            let label = format!("{k} ({n})  \u{2715}");
                            if ui
                                .button(label)
                                .on_hover_text("Said this many times; click to remove")
                                .clicked()
                            {
                                *remove = Some(k.clone());
                            }
                        }
                    });
                };
                if let Some((_, name, list)) = self.series.clone() {
                    widgets::section_header(ui, &format!("{name} only"));
                    chips(ui, &list, &mut remove_series);
                    ui.add_space(theme::SP_6);
                }
                widgets::section_header(ui, "All videos");
                chips(ui, &self.global.clone(), &mut remove_global);
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    suggest = widgets::button(ui, "Suggest from the transcript").clicked();
                    chapters = widgets::button(ui, "Chapters at keywords")
                        .on_hover_text(
                            "A chapter marker where each keyword is first said (at least a \
                             minute apart and from other chapters), named after it",
                        )
                        .clicked();
                });
                if !self.suggestions.is_empty() {
                    ui.add_space(theme::SP_6);
                    widgets::section_header(ui, "Suggestions");
                    let mut taken = None;
                    for (i, s) in self.suggestions.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if widgets::button(ui, "Add").clicked() {
                                taken = Some(i);
                            }
                            ui.label(RichText::new(&s.keyword).color(theme::TEXT));
                            ui.label(
                                RichText::new(format!("{}, said {}\u{d7}", s.why, s.count))
                                    .color(theme::TEXT_MUTED),
                            );
                        });
                    }
                    if let Some(i) = taken {
                        let s = self.suggestions.remove(i);
                        if self.series.is_some() {
                            add_series = Some(s.keyword);
                        } else {
                            add_global = Some(s.keyword);
                        }
                    }
                }
                if let Some((n, err)) = &self.note {
                    ui.add_space(theme::SP_6);
                    let c = if *err {
                        theme::EV_DEATH
                    } else {
                        theme::TEXT_MUTED
                    };
                    ui.label(RichText::new(n).color(c));
                }
                ui.set_min_size(vec2(380.0, 0.0));
            });
        self.open = window_open;
        if let Some(k) = remove_global {
            let list: Vec<String> = self.global.iter().filter(|x| **x != k).cloned().collect();
            self.save_global(list);
        }
        if let Some(k) = add_global {
            let mut list = self.global.clone();
            list.push(k);
            self.save_global(list);
            self.input.clear();
        }
        if let Some(k) = remove_series {
            let list: Vec<String> = self
                .series
                .as_ref()
                .map(|s| s.2.iter().filter(|x| **x != k).cloned().collect())
                .unwrap_or_default();
            self.save_series(&dir, list);
        }
        if let Some(k) = add_series {
            let mut list = self
                .series
                .as_ref()
                .map(|s| s.2.clone())
                .unwrap_or_default();
            list.push(k);
            self.save_series(&dir, list);
            self.input.clear();
        }
        if suggest {
            let mut known = self.global.clone();
            if let Some(s) = &self.series {
                known.extend(s.2.iter().cloned());
            }
            self.suggestions = keywords::suggest(&self.captions, &known, 15);
            self.note = self.suggestions.is_empty().then(|| {
                (
                    "Nothing to suggest (no transcript yet, or nothing stands out)".into(),
                    false,
                )
            });
        }
        if chapters {
            let existing: Vec<Ns> = project
                .markers
                .iter()
                .filter(|m| m.kind == MarkerKind::Chapter)
                .map(|m| m.at)
                .collect();
            let points = keywords::chapter_points(&self.hits, false, Ns(60_000_000_000), &existing);
            if points.is_empty() {
                out.toasts
                    .push(("No keyword is said where a chapter could go".into(), false));
            } else {
                out.toasts.push((
                    format!("Added {} chapters at keywords", points.len()),
                    false,
                ));
                out.edit = Some(EditCommand::Batch {
                    commands: points
                        .into_iter()
                        .map(|(at, name)| EditCommand::AddMarker {
                            at,
                            name,
                            kind: MarkerKind::Chapter,
                        })
                        .collect(),
                });
            }
        }
        out
    }
}
