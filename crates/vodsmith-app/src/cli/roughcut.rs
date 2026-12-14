//! `vodsmith roughcut`: propose cuts for dead air.
//!
//! Runs the analyses the scorer needs if they are not cached yet (silence,
//! activity, game events; all skipped by the job queue when cached), scores
//! them (`vodsmith_media::dead_air`) and issues one `Batch` of
//! `ClearPendingCuts` + `ProposeCuts`. Never applies cuts: they stay pending
//! until accepted. A transcript is used when one is cached, but is not
//! produced here (transcription is the optional `whisper` feature).

use anyhow::{Context, Result};
use clap::Args;
use serde::Serialize;
use vodsmith_core::model::{Author, CutId, CutStatus, NewSuggestedCut, SuggestedCut};
use vodsmith_core::roughcut::plan_rough_cut;
use vodsmith_core::session::ProjectSession;
use vodsmith_core::time::Ns;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::jobs::JobQueue;
use vodsmith_media::settings::AnalysisSettings;

use super::{Common, WriteOpts, live, print_json, project, report, report_written};
use crate::rough;

#[derive(Args)]
pub struct RoughCutArgs {
    /// Show what would be proposed without changing the project.
    #[arg(long)]
    pub dry_run: bool,
    /// Only read cached analysis; do not run missing silence/activity/event jobs.
    #[arg(long)]
    pub no_analyze: bool,
    /// Shortest dead-air stretch to propose, in seconds (default: the project's
    /// analysis settings, 8 s unless changed).
    #[arg(long)]
    pub min_cut: Option<f64>,
    /// Score a moment needs to count as dead air, 0 to 1 (default: the
    /// project's analysis settings, 0.75 unless changed).
    #[arg(long)]
    pub threshold: Option<f32>,
    /// Look at the timeline as it is cut now (the editor's "Rescan the
    /// edit"): quiet that the cuts brought together is found as one stretch.
    #[arg(long)]
    pub edited: bool,
    /// With --edited: also tighten mic pauses at least this many seconds
    /// long (0.3 s is left each side).
    #[arg(long)]
    pub pauses: Option<f64>,
    /// Put the game's voice-over first (also the Analysis setting): find it
    /// (transcribing the Game streams), boost the Game track over every line
    /// and duck the Mic track under it, in the same undo step.
    #[arg(long)]
    pub voice_over: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Serialize)]
pub struct CutOut {
    pub asset: String,
    pub start_ns: i64,
    pub end_ns: i64,
    pub confidence: f32,
    pub reason: String,
    /// Where the cut lands on the timeline (`start_ns`/`end_ns` are source
    /// time); empty when none of it is on the timeline.
    pub timeline: Vec<TimelineSpan>,
}

#[derive(Serialize)]
pub struct TimelineSpan {
    pub start_ns: i64,
    pub end_ns: i64,
}

#[derive(Serialize)]
pub struct RoughCutOut {
    pub revision: u64,
    pub applied: bool,
    pub proposed: usize,
    pub removed_ns: i64,
    pub skipped_rejected: usize,
    /// Dropped because another author already has a pending cut there.
    pub skipped_pending: usize,
    pub notes: Vec<String>,
    pub cleared_pending: usize,
    /// Edits that put the voice-over first (voice-over, boost, duck).
    pub voice_over_edits: usize,
    pub warnings: Vec<String>,
    pub cuts: Vec<CutOut>,
}

/// Queues what is missing for every asset and waits. Failures become warnings.
fn analyze(
    s: &ProjectSession,
    db: &CacheDb,
    settings: &AnalysisSettings,
    warnings: &mut Vec<String>,
    json: bool,
) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the job runtime")?;
    let queue = JobQueue::new(rt.handle().clone(), Some(db.clone()));
    let jobs = rough::submit_analysis(&queue, s.paths(), db, s.project(), settings, warnings);
    rt.block_on(rough::wait_all(
        &queue,
        jobs,
        warnings,
        |_, _, _| {},
        |what, cached| {
            if !json && !cached {
                eprintln!("analyzed: {what}");
            }
        },
    ));
    Ok(())
}

pub fn run(args: RoughCutArgs, common: &Common) -> Result<()> {
    if let Some(t) = args.threshold
        && !(0.0..=1.0).contains(&t)
    {
        return Err(super::CodedError::new(
            "bad_request",
            format!("--threshold must be between 0 and 1 (got {t})"),
        )
        .into());
    }
    if let Some(m) = args.min_cut
        && !m.is_finite()
    {
        return Err(super::CodedError::new(
            "bad_request",
            format!("--min-cut must be a finite number of seconds (got {m})"),
        )
        .into());
    }
    if let Some(m) = args.min_cut
        && m <= 0.0
    {
        return Err(super::CodedError::new(
            "bad_request",
            format!("--min-cut must be above zero seconds (got {m})"),
        )
        .into());
    }
    // A dry run only reads (analysis writes the cache, not the project), and
    // with the editor open the analysis runs here too: only the proposal goes
    // through its API, so nothing needs the project lock.
    let app = if args.dry_run {
        None
    } else {
        live::Api::running(common)?
    };
    let mut s = if args.dry_run || app.is_some() {
        project::open_read(common.project.as_deref())?
    } else {
        project::open(common.project.as_deref())?
    };
    if app.is_none() {
        super::check_expected_revision(&s, args.write.expected_revision)?;
    }
    if s.project().assets.is_empty() {
        return Err(super::CodedError::new(
            "nothing_to_do",
            "the project has no recordings; add some with `vodsmith add` first",
        )
        .into());
    }
    let db = CacheDb::open(s.paths())?;
    let mut settings = AnalysisSettings::load(s.paths())?;
    settings.rough_voice_over |= args.voice_over;
    let mut warnings = Vec::new();
    if !args.no_analyze {
        analyze(&s, &db, &settings, &mut warnings, common.json)?;
    }

    let params = rough::params(&settings, args.threshold, args.min_cut);
    let candidates: Vec<NewSuggestedCut> = if args.edited {
        rough::score_timeline(
            s.project(),
            &db,
            &settings,
            &params,
            args.pauses.map(Ns::from_secs_f64),
            &mut warnings,
        )?
    } else {
        rough::score(s.project(), &db, &settings, &params, &mut warnings)?
    };
    if args.no_analyze {
        // The scorer only knows the cache is thin; this is the next step.
        for w in warnings.iter_mut() {
            if w.contains("only 0 analysis signal(s)") {
                w.push_str(
                    "; no cached analysis - run without --no-analyze, or `vodsmith proxies` first if proxies are missing",
                );
            }
        }
    }

    let author = if args.write.agent {
        Author::Agent
    } else {
        Author::User
    };
    // Plan against the project as the editor has it now (it may have been
    // edited while the analysis ran).
    let live_view = match &app {
        Some(api) => Some(api.project()?),
        None => None,
    };
    let target = live_view.as_ref().map_or(s.project(), |v| &v.project);
    let plan = plan_rough_cut(target, candidates, author);
    let removed: i64 = plan.proposed.iter().map(|c| c.source.range.len().0).sum();
    let cuts: Vec<CutOut> = plan
        .proposed
        .iter()
        .map(|c| {
            // The same mapping `vodsmith cuts` shows.
            let as_cut = SuggestedCut {
                id: CutId(0),
                source: c.source,
                reason: c.reason.clone(),
                confidence: c.confidence,
                author,
                status: CutStatus::Pending,
            };
            CutOut {
                asset: c.source.asset.to_string(),
                start_ns: c.source.range.start.0,
                end_ns: c.source.range.end.0,
                confidence: c.confidence,
                reason: c.reason.clone(),
                timeline: target
                    .cut_timeline_ranges(&as_cut)
                    .into_iter()
                    .map(|r| TimelineSpan {
                        start_ns: r.start.0,
                        end_ns: r.end.0,
                    })
                    .collect(),
            }
        })
        .collect();

    let voice = if settings.rough_voice_over {
        let found = vodsmith_media::voiceover::cached_for_timeline(
            &db,
            target,
            &settings,
            &vodsmith_media::voiceover::VoiceOverParams::default(),
        );
        warnings.extend(found.problems.iter().cloned());
        if !found.missing.is_empty() {
            warnings.push(format!(
                "{} recording(s) without a voice-over transcript",
                found.missing.len()
            ));
        }
        rough::voice_over_first(target, &found)
    } else {
        Vec::new()
    };
    let voice_over_edits = voice.len();
    let command = rough::and_then(plan.command.clone(), voice);

    let mut applied = false;
    let mut outcome = None;
    let mut written = None;
    let mut revision = s.revision();
    if let (Some(cmd), false) = (command, args.dry_run) {
        match (&app, &live_view) {
            (Some(api), Some(view)) => {
                let expected = args.write.expected_revision.or(Some(view.project.revision));
                let (rev, w) = api.edit(cmd, author, expected)?;
                revision = rev;
                written = Some(w);
            }
            _ => {
                let o = s.execute(cmd, author, None, args.write.expected_revision)?;
                revision = o.revision;
                outcome = Some(o);
            }
        }
        applied = true;
    } else if let Some(view) = &live_view {
        revision = view.project.revision;
    }
    let out = RoughCutOut {
        revision,
        applied,
        proposed: plan.proposed.len(),
        removed_ns: removed,
        skipped_rejected: plan.skipped_rejected,
        skipped_pending: plan.skipped_pending,
        notes: plan.notes.clone(),
        cleared_pending: plan.cleared,
        voice_over_edits,
        warnings,
        cuts,
    };
    if common.json {
        return print_json(&out);
    }
    for w in &out.warnings {
        eprintln!("warning: {w}");
    }
    for c in &out.cuts {
        let at = if c.timeline.is_empty() {
            "stale".to_string()
        } else {
            c.timeline
                .iter()
                .map(|r| {
                    format!(
                        "{} - {}",
                        Ns(r.start_ns).to_clock(),
                        Ns(r.end_ns).to_clock()
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        println!(
            "{}  {}  conf {:.2}  {}",
            c.asset, at, c.confidence, c.reason
        );
    }
    println!(
        "{} cut(s) {}, {:.1} s of dead air; {} skipped (rejected before), {} skipped (already pending), {} old pending replaced",
        out.proposed,
        if args.dry_run {
            "found (dry run)"
        } else {
            "proposed"
        },
        Ns(out.removed_ns).as_secs_f64(),
        out.skipped_rejected,
        out.skipped_pending,
        out.cleared_pending
    );
    for n in &out.notes {
        println!("note: {n}");
    }
    if out.voice_over_edits > 0 {
        println!(
            "voice-over first: {} edit(s) {} (the voice-over, a boost on the Game track over the mic, a duck under it on the Mic track)",
            out.voice_over_edits,
            if args.dry_run {
                "would be made"
            } else {
                "made"
            }
        );
    }
    if let Some(o) = outcome {
        report(&o, false)?;
    }
    if let Some(w) = written {
        report_written(revision, &w, false)?;
    }
    Ok(())
}

/// The rough cut of a project just prepared in the background (the
/// preparer's after-ready step): proposed as the user's own, like the
/// editor's Generate, so the episode opens ready to review. Only a project
/// that never had suggested cuts gets one, so a rough cut already reviewed
/// (or cleared) is not proposed again; one open in the editor is left alone
/// (the open fails on its lock).
pub fn after_prepare(dir: &std::path::Path) -> std::result::Result<String, String> {
    let mut s = ProjectSession::open(dir).map_err(|e| format!("not opened: {e}"))?;
    if !s.project().suggested_cuts.is_empty() {
        return Ok("it has suggested cuts already".into());
    }
    if s.project().assets.is_empty() {
        return Ok("no recordings".into());
    }
    let db = CacheDb::open(s.paths()).map_err(|e| e.to_string())?;
    let settings = AnalysisSettings::load(s.paths()).map_err(|e| e.to_string())?;
    let mut warnings = Vec::new();
    analyze(&s, &db, &settings, &mut warnings, true).map_err(|e| e.to_string())?;
    let params = rough::params(&settings, None, None);
    let candidates = rough::score(s.project(), &db, &settings, &params, &mut warnings)
        .map_err(|e| e.to_string())?;
    let plan = plan_rough_cut(s.project(), candidates, Author::User);
    let n = plan.proposed.len();
    if let Some(cmd) = plan.command {
        s.execute(cmd, Author::User, None, None)
            .map_err(|e| e.to_string())?;
    }
    for w in &warnings {
        tracing::info!("rough cut {}: {w}", dir.display());
    }
    Ok(format!("rough cut: {n} cut(s) proposed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_background_rough_cut_leaves_empty_and_reviewed_projects_alone() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("ep");
        let s = ProjectSession::create(
            &dir,
            vodsmith_core::testutil::project_with_assets().settings,
        )
        .unwrap();
        drop(s);
        assert_eq!(after_prepare(&dir).unwrap(), "no recordings");

        // A project with suggested cuts (pending, or all decided) keeps them.
        let mut s = ProjectSession::open(&dir).unwrap();
        let p = vodsmith_core::testutil::project_with_assets();
        let asset = p.assets[0].clone();
        s.execute(
            vodsmith_core::edit::EditCommand::AddAsset {
                asset: asset.clone(),
            },
            Author::User,
            None,
            None,
        )
        .unwrap();
        s.execute(
            vodsmith_core::edit::EditCommand::ProposeCuts {
                cuts: vec![NewSuggestedCut {
                    source: vodsmith_core::model::SourceRange {
                        asset: asset.id,
                        range: vodsmith_core::time::Range::new(Ns(0), Ns(1_000_000_000)),
                    },
                    reason: "test".into(),
                    confidence: 0.9,
                }],
            },
            Author::User,
            None,
            None,
        )
        .unwrap();
        let revision = s.revision();
        drop(s);
        assert_eq!(
            after_prepare(&dir).unwrap(),
            "it has suggested cuts already"
        );
        assert_eq!(ProjectSession::open(&dir).unwrap().revision(), revision);
    }
}
