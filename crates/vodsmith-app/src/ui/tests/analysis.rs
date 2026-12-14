//! Transcription and the other analyses can be found and started
//! from the Analyze menu, the Media tab and the transcript panel. Whisper is
//! replaced by a fake job that "transcribes" instantly.

use egui_kittest::kittest::Queryable;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Asset, AudioRole, Author};
use vodsmith_core::testutil::project_with_assets;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::jobs::{JobKind, JobState};

use super::Editor;
use crate::ui::analysis::{Analysis, NO_TRANSCRIPTION};
use crate::ui::panels::left::Tab;

/// A recording that is not on disk and not on the timeline: enough for the
/// analysis state (the fake job reads nothing).
fn recording(mic: bool) -> Asset {
    let mut a = project_with_assets().assets[0].clone();
    if !mic {
        for s in &mut a.audio {
            s.role = AudioRole::Game;
        }
    }
    a
}

impl Editor {
    fn with_asset(mic: bool) -> Editor {
        let mut ed = Editor::new();
        ed.app_mut().use_fake_transcriber();
        ed.app()
            .shared()
            .unwrap()
            .execute(
                EditCommand::AddAsset {
                    asset: recording(mic),
                },
                Author::User,
                None,
                None,
            )
            .unwrap();
        ed.settle("the recording is in the project", |a| {
            a.project().is_some_and(|p| !p.assets.is_empty())
        });
        ed.app_mut().left_tab = Tab::Analysis;
        ed.frames(2);
        ed
    }

    /// Clicks the left-most node with this label (the menu item, not the
    /// button of the same name in the right panel).
    fn click_leftmost(&mut self, label: &str) {
        self.wait_for_label(label);
        self.h
            .get_all_by_label(label)
            .min_by(|a, b| a.rect().center().x.total_cmp(&b.rect().center().x))
            .expect("a node")
            .click();
        self.frames(3);
    }

    fn transcript_text(&self) -> Option<String> {
        let db = CacheDb::open(&ProjectPaths::new(self.project_dir())).unwrap();
        let key = self.project().assets[0].cache_key.clone();
        vodsmith_media::transcript::load_any(&db, &key, "medium.en").map(|t| t.text())
    }

    fn transcript_jobs(&self) -> usize {
        self.app()
            .jobs_for_test()
            .unwrap()
            .statuses()
            .iter()
            .filter(|s| s.kind == JobKind::Transcript)
            .count()
    }
}

#[test]
fn analyze_menu_transcribe_starts_the_job_and_the_transcript_appears() {
    let mut ed = Editor::with_asset(true);
    assert!(ed.has_label("No transcript yet"));
    assert!(ed.has_label("Transcribes audio track 1 (mic)"));
    ed.click("Analyze");
    ed.click_leftmost("Transcribe");
    ed.settle("the job ran", |a| {
        a.jobs_for_test().is_some_and(|q| {
            q.statuses()
                .iter()
                .any(|s| s.kind == JobKind::Transcript && s.state.is_finished())
        })
    });
    assert!(ed.transcript_text().is_some(), "the transcript is cached");
    ed.wait_for_label("Transcript done \u{b7} medium.en");
    assert!(ed.has_label("Re-transcribe"), "the button now re-runs");
}

#[test]
fn re_transcribe_asks_first_and_replaces_the_transcript() {
    let mut ed = Editor::with_asset(true);
    ed.click("Transcribe");
    ed.wait_for_label("Re-transcribe");
    let first = ed.transcript_text().expect("a transcript");
    let jobs = ed.transcript_jobs();

    // Cancel: nothing changes.
    ed.click("Re-transcribe");
    assert!(ed.app().retranscribe_dialog_open());
    assert_eq!(ed.transcript_jobs(), jobs, "nothing ran yet");
    ed.click("Cancel");
    assert!(!ed.app().retranscribe_dialog_open());
    ed.frames(5);
    assert_eq!(ed.transcript_jobs(), jobs);
    assert_eq!(ed.transcript_text().as_deref(), Some(first.as_str()));

    // Confirm: a new run replaces it.
    ed.click("Re-transcribe");
    assert!(ed.app().retranscribe_dialog_open());
    ed.click_leftmost("Re-transcribe");
    ed.settle("a second job ran", |a| {
        a.jobs_for_test().is_some_and(|q| {
            q.statuses()
                .iter()
                .filter(|s| s.kind == JobKind::Transcript && s.state.is_finished())
                .count()
                >= 2
        })
    });
    let second = ed.transcript_text().expect("a transcript");
    assert_ne!(first, second, "the transcript was replaced");
}

#[test]
fn analysis_tab_has_a_row_per_analysis() {
    let mut ed = Editor::with_asset(true);
    // Reached the way a user does: the tab next to Media.
    ed.app_mut().left_tab = Tab::Media;
    ed.click("Analysis");
    assert_eq!(ed.app().left_tab, Tab::Analysis);
    for label in ["Transcript", "Silence", "Activity", "Run all analysis"] {
        assert!(ed.has_label(label), "{label}");
    }
    assert!(ed.has_label("Settings\u{2026}"));
    // The transcript row runs the (fake) transcription and then offers Re-run.
    ed.h.get_all_by_label("Run")
        .next()
        .expect("a Run button")
        .click();
    ed.settle("transcribed", |a| {
        a.jobs_for_test().is_some_and(|q| {
            q.statuses()
                .iter()
                .any(|s| s.kind == JobKind::Transcript && s.state.is_finished())
        })
    });
    ed.wait_for_label("Re-run");
}

#[test]
fn without_a_mic_track_it_says_so_and_offers_the_track_roles() {
    let mut ed = Editor::with_asset(false);
    assert!(ed.has_label("No audio track is marked as the mic"));
    assert!(!ed.app().track_roles_open());
    ed.click_leftmost("Change track roles\u{2026}");
    assert!(ed.app().track_roles_open());
    ed.wait_for_label("Track roles");
    // The button says why it cannot run.
    assert!(ed.has_label("no mic track"));
    assert_eq!(ed.transcript_jobs(), 0);
}

#[test]
fn a_build_without_whisper_says_so_everywhere() {
    let mut ed = Editor::with_asset(true);
    ed.app_mut().use_no_transcriber();
    ed.frames(3);
    // Panel header and Analysis row.
    ed.wait_for_label(NO_TRANSCRIPTION);
    assert!(ed.h.get_all_by_label(NO_TRANSCRIPTION).count() >= 2);
    // The menu item is there (disabled), with the reason beside it.
    ed.click("Analyze");
    let item =
        ed.h.get_all_by_label("Transcribe")
            .min_by(|a, b| a.rect().center().x.total_cmp(&b.rect().center().x))
            .expect("the menu item is shown, not hidden");
    assert!(format!("{item:?}").contains("disabled: true"));
}

// ---- editing the track roles ----

impl Editor {
    fn mic_stream(&self) -> Option<usize> {
        self.project().assets[0]
            .audio
            .iter()
            .position(|s| s.role == AudioRole::Mic)
    }

    fn transcribe_and_wait(&mut self) {
        self.click("Transcribe");
        self.wait_for_label("Re-transcribe");
    }
}

#[test]
fn changing_the_mic_is_one_undo_step_and_marks_the_transcript_out_of_date() {
    let mut ed = Editor::with_asset(true);
    ed.transcribe_and_wait();
    ed.wait_for_label("Transcript done \u{b7} medium.en");
    assert_eq!(ed.mic_stream(), Some(0));
    let steps = ed.undo_log().len();

    // The window lists the streams; swap the roles of the two and apply.
    ed.click_leftmost("Change track roles\u{2026}");
    assert!(ed.app().track_roles_open());
    ed.wait_for_label("Apply roles");
    ed.app_mut().pick_role(0, AudioRole::Game);
    ed.app_mut().pick_role(1, AudioRole::Mic);
    ed.click("Apply roles");
    ed.frames(3);
    assert!(!ed.app().track_roles_open(), "the window closes");

    assert_eq!(ed.mic_stream(), Some(1));
    let log = ed.undo_log();
    assert_eq!(log.len(), steps + 1, "one undo step");
    assert_eq!(log.last().unwrap().0, Author::User);

    // The old transcript is flagged, and Re-transcribe uses the new stream
    // without asking.
    ed.wait_for_label("Transcript out of date: the mic track changed");
    let jobs = ed.transcript_jobs();
    ed.click("Re-transcribe");
    assert!(!ed.app().retranscribe_dialog_open());
    ed.settle("a second job ran", |a| {
        a.jobs_for_test().is_some_and(|q| {
            q.statuses()
                .iter()
                .filter(|s| s.kind == JobKind::Transcript && s.state.is_finished())
                .count()
                > jobs
        })
    });
    ed.wait_for_label("Transcript done \u{b7} medium.en");
    assert!(!ed.has_label("Transcript out of date: the mic track changed"));

    // Undo puts the roles back, and the new transcript is now the old one's
    // opposite: out of date again.
    ed.ctrl(egui::Key::Z);
    assert_eq!(ed.mic_stream(), Some(0));
    ed.wait_for_label("Transcript out of date: the mic track changed");
}

#[test]
fn remembering_the_roles_sets_the_default_for_that_layout() {
    let mut ed = Editor::with_asset(true);
    ed.click_leftmost("Change track roles\u{2026}");
    ed.wait_for_label("Apply roles");
    ed.app_mut().pick_role(0, AudioRole::Unused);
    ed.app_mut().pick_role(1, AudioRole::Mic);
    // "Remember" is on by default.
    ed.click("Apply roles");
    ed.frames(3);
    let asset = ed.project().assets[0].clone();
    assert_eq!(
        ed.app().remembered_roles(&asset),
        Some(vec![AudioRole::Unused, AudioRole::Mic])
    );
}

#[test]
fn not_remembering_leaves_the_defaults_alone() {
    let mut ed = Editor::with_asset(true);
    ed.click_leftmost("Change track roles\u{2026}");
    ed.wait_for_label("Apply roles");
    ed.click("Remember for recordings like this");
    ed.app_mut().pick_role(0, AudioRole::Music);
    ed.click("Apply roles");
    ed.frames(3);
    let asset = ed.project().assets[0].clone();
    assert_eq!(asset.audio[0].role, AudioRole::Music);
    assert_eq!(ed.app().remembered_roles(&asset), None);
}

#[test]
fn the_silence_row_goes_out_of_date_when_the_mic_stream_changes() {
    use vodsmith_media::cache::{Artifact, ArtifactKind};
    use vodsmith_media::settings::AnalysisSettings;
    use vodsmith_media::silence::SilenceResult;

    let mut ed = Editor::with_asset(true);
    // Mic silence exists for stream 0, the mic.
    let db = CacheDb::open(&ProjectPaths::new(ed.project_dir())).unwrap();
    let key = ed.project().assets[0].cache_key.clone();
    let sil = SilenceResult {
        window: vodsmith_core::time::Ns(50_000_000),
        ranges: vec![],
        rms_db: vec![],
    };
    db.put_artifact(&Artifact::ready(
        &key,
        ArtifactKind::Silence,
        &AnalysisSettings::default().mic_params().hash(0),
        None,
        Some(sil.encode()),
    ))
    .unwrap();
    ed.wait_for_label("done");
    assert!(!ed.has_label("out of date"));

    ed.click_leftmost("Change track roles\u{2026}");
    ed.wait_for_label("Apply roles");
    ed.app_mut().pick_role(0, AudioRole::Game);
    ed.app_mut().pick_role(1, AudioRole::Mic);
    ed.click("Apply roles");
    ed.wait_for_label("out of date");
    // Activity does not depend on the mic.
    assert_eq!(ed.h.get_all_by_label("out of date").count(), 1);
}

/// Clicks the Run (or Re-run) button on the row labelled `row` in the
/// Analysis tab ("Silence", "Activity", ...): the button level with a
/// label of that text (the name shows elsewhere too, without a button).
fn click_run(ed: &mut Editor, row: &str) {
    let rows: Vec<f32> =
        ed.h.query_all_by_value(row)
            .map(|n| n.rect().center().y)
            .collect();
    ed.h.query_all_by_label("Run")
        .chain(ed.h.query_all_by_label("Re-run"))
        .find(|n| {
            let y = n.rect().center().y;
            rows.iter().any(|r| (r - y).abs() < 4.0)
        })
        .expect("the row's Run button")
        // Through accesskit: the button can move sideways between frames
        // (the status column follows its text), and a pointer click at
        // last frame's place would miss it.
        .click_accesskit();
    ed.frames(3);
}

/// Backlog 53rup78 / th05s84: Run on activity (or silence) right after a
/// recording is added, while its proxy is still being built, used to queue
/// nothing. Now it waits for the proxy and then runs by itself.
#[test]
fn silence_and_activity_run_before_the_proxy_is_built() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.app_mut().left_tab = Tab::Analysis;
    let finished = |a: &crate::ui::app::VodsmithApp, kind: JobKind| {
        a.jobs_for_test().is_some_and(|q| {
            q.statuses()
                .iter()
                .any(|s| s.kind == kind && s.state == JobState::Done)
        })
    };
    // The rows are enabled once the analysis view has refreshed.
    ed.settle("both rows can run", |a| {
        let v = a.analysis_view();
        [Analysis::Silence, Analysis::Activity]
            .iter()
            .all(|r| v.state(*r).is_some_and(|s| s.can_run()))
    });
    let building = ed
        .app()
        .jobs_for_test()
        .unwrap()
        .statuses()
        .iter()
        .any(|s| s.kind == JobKind::Proxy && !s.state.is_finished());
    click_run(&mut ed, "Activity");
    // A run asked for while the proxy is building waits for its file. The
    // file can be written before the job is marked finished, so the proxy
    // can be ready by the click even though the job still showed running:
    // then there is nothing to wait for.
    if building {
        let key = ed.project().assets[0].cache_key.clone();
        let paths = ProjectPaths::new(ed.project_dir());
        let proxy =
            vodsmith_media::proxy::video_path(&vodsmith_media::proxy::proxy_dir(&paths, &key));
        assert!(
            ed.has_label("waiting for proxy") || proxy.is_file(),
            "the run neither waits nor has its proxy"
        );
    }
    click_run(&mut ed, "Silence");
    // The video proxy is built first; under a parallel test run that alone
    // can take most of one TIMEOUT, so allow a few.
    let mut waited = 0;
    while let Err(e) =
        ed.try_settle(|a| finished(a, JobKind::Activity) && finished(a, JobKind::Silence))
    {
        waited += 1;
        assert!(waited < 4, "activity and silence did not run: {e}");
    }
}

/// Adding a recording to a transcribe build with no whisper model
/// installed queues no transcript and shows no error: the automatic
/// transcription stays quiet, and the Transcribe button says what is
/// missing.
#[cfg(feature = "transcribe")]
#[test]
fn adding_a_recording_without_a_model_neither_transcribes_nor_complains() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    // Looked up once the editor has set up its own folders.
    let model = vodsmith_media::settings::AnalysisSettings::default().whisper_model;
    if !matches!(vodsmith_media::models::installed_path(&model), Ok(None)) {
        eprintln!("skipping: whisper model {model} is installed");
        return;
    }
    // The transcript would be queued once the proxy audio exists, and its
    // failure reported with the rest of the derived media.
    ed.settle("the derived media is built", |a| {
        a.jobs_for_test().is_some_and(|q| {
            q.statuses()
                .iter()
                .any(|s| s.kind == JobKind::Proxy && s.state == JobState::Done)
        })
    });
    ed.frames(10);
    assert_eq!(ed.transcript_jobs(), 0);
    let toasts = ed.app().toast_texts();
    assert!(
        !toasts.iter().any(|t| t.contains("transcript")),
        "toasts: {toasts:?}"
    );
}
