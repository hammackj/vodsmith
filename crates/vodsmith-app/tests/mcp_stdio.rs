//! End-to-end check of `vodsmith mcp`: spawn the real binary, speak
//! MCP over its stdio with rmcp's client, and verify that tool calls edit the
//! project as the agent and undo as one group.
//!
//! Two setups: no app running (the subcommand owns the project), and a
//! running app (an `ApiServer` in this process; the subcommand proxies to it
//! through the lock file and token).

mod common;

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Value, json};
use vodsmith_api::{ApiConfig, ApiServer, SharedSession};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{A1, V1, clip, project_with_assets, secs};
use vodsmith_core::time::FrameRate;

/// V1: c10 = source 0..30 at 0, c11 = source 40..50 at 30; A1: c12 at 0..30.
fn seed(session: &SharedSession) {
    let user = |cmd| session.execute(cmd, Author::User, None, None).unwrap();
    user(EditCommand::AddAsset {
        asset: project_with_assets().assets[0].clone(),
    });
    let mut second = clip(11, V1, secs(30), secs(10));
    second.source_in = secs(40);
    user(EditCommand::InsertClips {
        clips: vec![
            clip(10, V1, secs(0), secs(30)),
            second,
            clip(12, A1, secs(0), secs(30)),
        ],
    });
}

fn settings() -> ProjectSettings {
    ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080)
}

type Client = RunningService<RoleClient, ()>;

async fn connect(dir: &std::path::Path) -> Client {
    let cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_vodsmith")).configure(|c| {
        common::isolate(c.as_std_mut());
        c.arg("mcp").arg("-p").arg(dir);
    });
    ().serve(TokioChildProcess::new(cmd).unwrap())
        .await
        .unwrap()
}

async fn call(client: &Client, tool: &'static str, args: Value) -> (bool, Value) {
    let params = CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone());
    let r: CallToolResult = client.call_tool(params).await.unwrap();
    let text = r.content[0].as_text().expect("a text result").text.clone();
    (
        r.is_error.unwrap_or(false),
        serde_json::from_str(&text).unwrap(),
    )
}

#[tokio::test]
async fn lists_every_tool_with_a_description() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    drop(ProjectSession::create(&dir, settings()).unwrap());

    let client = connect(&dir).await;
    let tools = client.list_all_tools().await.unwrap();
    let mut names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    names.sort();
    let mut want = vec![
        "project_status",
        "timeline_summary",
        "transcript",
        "events",
        "suggested_cuts",
        "find",
        "propose_cuts",
        "apply_cuts",
        "split",
        "ripple_delete",
        "trim",
        "move_clip",
        "set_volume",
        "transcribe",
        "trim_ends",
        "set_track_roles",
        "apply_gain_preset",
        "set_speed",
        "set_audio_cut",
        "punch_in",
        "suggest_punch_ins",
        "accept_punch_in_suggestions",
        "reject_punch_in_suggestions",
        "list_effect_kinds",
        "list_effects",
        "add_effect",
        "edit_effect",
        "set_effect_keys",
        "remove_effect",
        "move_effect",
        "add_marker",
        "add_chapter",
        "add_title",
        "edit_title",
        "add_overlay",
        "edit_overlay",
        "set_metadata",
        "add_transition",
        "set_transition",
        "remove_transition",
        "set_clip_fades",
        "get_episode",
        "grab_frame",
        "make_thumbnail",
        "render_thumbnail",
        "get_thumbnail_layout",
        "set_episode",
        "set_series_logo",
        "media_status",
        "jobs",
        "relink",
        "list_shorts",
        "add_short",
        "edit_short",
        "set_short_crop",
        "remove_short",
        "render_short",
        "suggest_shorts",
        "accept_short_suggestions",
        "reject_short_suggestions",
        "begin_group",
        "credit_roll_from_members",
        "credit_roll_status",
        "list_outros",
        "list_render_queue",
        "add_to_render_queue",
        "add_recordings",
        "youtube_status",
        "list_series",
        "create_series",
        "list_episodes",
        "create_episode",
        "prepare_episodes",
        "library_jobs",
        "update_outro",
        "render_outro",
        "keyword_hits",
        "suggest_keywords",
        "keyword_chapters",
        "list_keywords",
        "set_keywords",
        "description_defaults",
        "set_description_defaults",
        "list_videos",
        "create_video",
        "set_release_date",
        "set_summary",
        "set_guide_url",
        "render_status",
        "suggest_titles",
        "start_render_queue",
        "open_in_editor",
        "episode_status",
        "find_new_recordings",
        "set_episode_info",
        "list_presets",
        "set_default_preset",
        "end_group",
    ];
    want.sort();
    assert_eq!(names, want);
    for t in &tools {
        assert!(
            t.description.as_deref().is_some_and(|d| d.len() > 30),
            "{} needs a description",
            t.name
        );
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn media_status_reports_online_state() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    drop(ProjectSession::create(&dir, settings()).unwrap());
    let client = connect(&dir).await;
    let (err, v) = call(&client, "media_status", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["offline"], 0, "{v}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn transcribe_without_an_editor_points_at_the_cli() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    drop(ProjectSession::create(&dir, settings()).unwrap());
    let client = connect(&dir).await;
    let (err, v) = call(&client, "transcribe", json!({ "force": true })).await;
    assert!(err, "{v}");
    assert_eq!(v["error"]["code"], "bad_request");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("vodsmith transcribe"),
        "{v}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn direct_mode_edits_the_project_as_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    seed(&SharedSession::new(
        ProjectSession::create(&dir, settings()).unwrap(),
    ));
    // (the session above is dropped here, releasing the lock)

    let client = connect(&dir).await;
    let (err, v) = call(&client, "project_status", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["clip_count"], 3);
    let rev = v["revision"].as_u64().unwrap();

    let (err, v) = call(&client, "timeline_summary", json!({ "track": "t1" })).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["clips"]["total"], 2);

    // A stale revision is refused with the reason, as an error result.
    let (err, v) = call(
        &client,
        "split",
        json!({ "at": "10s", "expected_revision": rev + 5 }),
    )
    .await;
    assert!(err);
    assert_eq!(v["error"]["code"], "revision_mismatch");

    // Propose, group two edits, finish.
    let (err, v) = call(
        &client,
        "propose_cuts",
        json!({ "ranges": [{ "start": "10s", "end": "12s" }], "reason": "dead air" }),
    )
    .await;
    assert!(!err, "{v}");
    let (_, cuts) = call(&client, "suggested_cuts", json!({ "status": "pending" })).await;
    assert_eq!(cuts["data"]["total"], 1);

    let (err, g) = call(&client, "begin_group", json!({ "label": "Tidy" })).await;
    assert!(!err, "{g}");
    call(&client, "split", json!({ "at": "20s", "clips": ["c10"] })).await;
    call(
        &client,
        "add_chapter",
        json!({ "at": "5s", "name": "Intro" }),
    )
    .await;
    let (err, e) = call(&client, "end_group", json!({})).await;
    assert!(!err && e["data"]["closed"] == true, "{e}");

    let (err, v) = call(
        &client,
        "add_title",
        json!({ "start": "2s", "duration": "3s", "text": "Hello", "style": "top" }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(&client, "timeline_summary", json!({ "track": "t2" })).await;
    assert!(!err, "{v}");
    let title = &v["data"]["clips"]["items"][0];
    assert_eq!(title["text"], "Hello");
    let id = title["id"].as_str().unwrap().to_string();
    let (err, v) = call(&client, "edit_title", json!({ "clip": id, "text": "Bye" })).await;
    assert!(!err, "{v}");
    client.cancel().await.unwrap();

    // The change is on disk, journaled as the agent, grouped.
    let session = ProjectSession::open(&dir).unwrap();
    let p = session.project();
    assert_eq!(p.suggested_cuts.len(), 1);
    assert_eq!(p.suggested_cuts[0].author, Author::Agent);
    assert_eq!(p.markers.len(), 1);
    let entries = session.stack().entries();
    let agent: Vec<_> = entries
        .iter()
        .filter(|e| e.author == Author::Agent)
        .collect();
    assert_eq!(
        agent.len(),
        5,
        "propose, two grouped edits, add and edit title"
    );
    assert!(p.clips.iter().any(|c| matches!(&c.content, vodsmith_core::model::ClipContent::Title { text, .. } if text == "Bye")));
    assert!(agent.iter().all(|e| e.group.is_some()));
    assert_eq!(agent[1].group, agent[2].group);
    assert_ne!(agent[0].group, agent[1].group);
    assert!(
        session
            .stack()
            .undo_label()
            .is_some_and(|l| l.starts_with("Agent: Edit title"))
    );
}

#[tokio::test]
async fn proxy_mode_edits_the_running_app_live() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    let server = ApiServer::start(
        &tokio::runtime::Handle::current(),
        shared.clone(),
        &ApiConfig::default(),
    )
    .unwrap();
    let mut changes = shared.subscribe();
    let base = shared.revision();

    // The subcommand finds the app through the lock file and token.
    let client = connect(&dir).await;
    let (err, v) = call(&client, "project_status", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["revision"], base);

    let (err, v) = call(
        &client,
        "propose_cuts",
        json!({ "ranges": [{ "start": "28s", "end": "32s" }], "reason": "slow" }),
    )
    .await;
    assert!(!err, "{v}");
    let c = changes.recv().await.unwrap();
    assert_eq!(c.author, Author::Agent);
    assert_eq!(shared.snapshot().suggested_cuts.len(), 2);

    // Errors keep their code through the proxy.
    let (err, v) = call(
        &client,
        "trim",
        json!({ "clip": "c999", "edge": "in", "to": "1s" }),
    )
    .await;
    assert!(err);
    assert_eq!(v["error"]["code"], "edit_rejected");

    // An open group is closed when the agent disconnects, and one undo takes
    // the whole group back.
    call(&client, "begin_group", json!({ "label": "Two edits" })).await;
    call(&client, "split", json!({ "at": "20s", "clips": ["c10"] })).await;
    call(&client, "add_marker", json!({ "at": "5s", "name": "m" })).await;
    assert!(shared.agent_group_open());
    client.cancel().await.unwrap();
    let mut closed = false;
    for _ in 0..50 {
        if !shared.agent_group_open() {
            closed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(closed, "disconnecting must close the agent's group");

    shared.undo_last_agent_group().unwrap();
    let p = shared.snapshot();
    assert!(p.markers.is_empty());
    assert_eq!(p.clips.len(), 3, "the split went with the group");
    assert_eq!(
        p.suggested_cuts.len(),
        2,
        "the earlier proposal is its own step"
    );
    shared.undo_last_agent_group().unwrap();
    assert!(shared.snapshot().suggested_cuts.is_empty());
    drop(server);
}

#[tokio::test]
async fn bad_arguments_and_reads_answer_with_the_json_error_envelope() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    seed(&SharedSession::new(
        ProjectSession::create(&dir, settings()).unwrap(),
    ));
    let client = connect(&dir).await;

    // B39: a missing field is a tool error result in the envelope, not text.
    let (err, v) = call(&client, "split", json!({})).await;
    assert!(err);
    assert_eq!(v["error"]["code"], "bad_request", "{v}");
    assert!(v["error"]["message"].as_str().unwrap().contains("`at`"));
    let (err, v) = call(&client, "timeline_summary", json!({ "limit": "many" })).await;
    assert!(err);
    assert_eq!(v["error"]["code"], "bad_request", "{v}");

    // B22, B26, B27: read parameters are validated.
    for (tool, args) in [
        ("timeline_summary", json!({ "start": "5s", "end": "2s" })),
        ("transcript", json!({ "start": "-1s" })),
        ("events", json!({ "start": "2s", "end": "1s" })),
        ("suggested_cuts", json!({ "min_confidence": 2.0 })),
        ("timeline_summary", json!({ "limit": 0 })),
        ("find", json!({ "q": "" })),
    ] {
        let (err, v) = call(&client, tool, args.clone()).await;
        assert!(err, "{tool} {args}: {v}");
        assert_eq!(v["error"]["code"], "bad_request", "{tool} {args}: {v}");
    }
    let (_, v) = call(&client, "find", json!({ "query": "" })).await;
    assert!(v["error"]["message"].as_str().unwrap().contains("`query`"));

    // B21: no transcript is reported, not silent.
    let (err, v) = call(&client, "transcript", json!({})).await;
    assert!(!err, "{v}");
    assert!(
        v["data"]["warnings"][0]
            .as_str()
            .unwrap()
            .contains("no transcript"),
        "{v}"
    );

    // B38: an unknown track is not found.
    let (err, v) = call(&client, "timeline_summary", json!({ "track": "t99" })).await;
    assert!(err);
    assert_eq!(v["error"]["code"], "not_found", "{v}");

    // B37: a second begin_group is refused, naming the first.
    let (err, _) = call(&client, "begin_group", json!({ "label": "A" })).await;
    assert!(!err);
    let (err, v) = call(&client, "begin_group", json!({ "label": "B" })).await;
    assert!(err);
    assert_eq!(v["error"]["code"], "group_already_open", "{v}");
    assert!(v["error"]["message"].as_str().unwrap().contains("\"A\""));
    let (err, _) = call(&client, "end_group", json!({})).await;
    assert!(!err);

    // B06: project_status counts undoable steps (a group is one).
    let (_, before) = call(&client, "project_status", json!({})).await;
    call(&client, "begin_group", json!({ "label": "G" })).await;
    call(&client, "split", json!({ "at": "20s", "clips": ["c10"] })).await;
    call(&client, "split", json!({ "at": "5s", "clips": ["c10"] })).await;
    call(&client, "end_group", json!({})).await;
    let (_, after) = call(&client, "project_status", json!({})).await;
    assert_eq!(
        after["data"]["undo_depth"].as_u64().unwrap(),
        before["data"]["undo_depth"].as_u64().unwrap() + 1
    );
    client.cancel().await.unwrap();
}

/// `grab_frame` and `make_thumbnail` over MCP, on a project whose
/// recording is a real fixture.
#[tokio::test]
async fn grab_frame_and_make_thumbnail_tools() {
    let Some(fx) = vodsmith_media::testsupport::fixtures_dir() else {
        eprintln!("skipping: run scripts/gen-fixtures.sh");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    {
        use vodsmith_core::model::AudioRole;
        use vodsmith_media::ingest::{self, IngestOptions};
        let mut s =
            ProjectSession::create(&dir, ProjectSettings::new(FrameRate::new(60, 1), 640, 360))
                .unwrap();
        let a = ingest::prepare(&fx.join("a.mov")).unwrap();
        let mut roles = vec![AudioRole::Unused; a.probe.audio.len()];
        roles[0] = AudioRole::Game;
        ingest::place(&mut s, &a, &roles, &IngestOptions::default()).unwrap();
    }
    let client = connect(&dir).await;

    // Missing and bad arguments are bad_request.
    let (err, v) = call(&client, "grab_frame", json!({})).await;
    assert!(err);
    assert_eq!(v["error"]["code"], "bad_request", "{v}");
    let (err, v) = call(&client, "grab_frame", json!({ "at": [] })).await;
    assert!(err && v["error"]["code"] == "bad_request", "{v}");
    let (err, v) = call(&client, "grab_frame", json!({ "at": ["600s"] })).await;
    assert!(err, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("nothing on the video"),
        "{v}"
    );
    let (err, v) = call(&client, "make_thumbnail", json!({})).await;
    assert!(err && v["error"]["code"] == "bad_request", "{v}");

    // A frame, with a marker as the agent.
    let (err, v) = call(
        &client,
        "grab_frame",
        json!({ "at": ["1s"], "marker": true }),
    )
    .await;
    assert!(!err, "{v}");
    let frame = v["data"]["frames"][0]["path"].as_str().unwrap().to_string();
    assert!(std::path::Path::new(&frame).is_file());
    assert_eq!(v["data"]["frames"][0]["timeline_ns"], 1_000_000_000i64);
    assert!(v["data"]["marker"]["summary"].as_str().is_some(), "{v}");
    let summary = v["data"]["marker"]["summary"].as_str().unwrap();
    assert!(summary.to_lowercase().contains("marker"), "{summary}");

    // The thumbnail (needs Krita).
    if vodsmith_media::kra::kritarunner().is_some() {
        let tmpl = tmp.path().join("t.kra");
        vodsmith_media::testsupport::synthetic_kra(&tmpl, 640, 360, 1);
        let (err, v) = call(
            &client,
            "make_thumbnail",
            json!({ "image": frame, "template": tmpl, "save_episode": true }),
        )
        .await;
        assert!(!err, "{v}");
        assert_eq!(v["data"]["episode"], 2, "{v}");
        assert_eq!(v["data"]["episode_saved"], true, "{v}");
        let (_, e) = call(&client, "get_episode", json!({})).await;
        assert_eq!(e["data"]["episode"], 2, "{e}");
        // The .kra exists now: the second call is already_exists.
        let (err, v) = call(
            &client,
            "make_thumbnail",
            json!({ "image": frame, "template": tmpl }),
        )
        .await;
        assert!(err, "{v}");
        assert_eq!(v["error"]["code"], "already_exists", "{v}");
    }
    client.cancel().await.unwrap();
}

/// `trim_ends` with `dry_run`, then for real, as the agent.
#[tokio::test]
async fn trim_ends_tool_shows_then_applies() {
    use vodsmith_media::cache::{Artifact, ArtifactKind, CacheDb};
    use vodsmith_media::settings::AnalysisSettings;
    use vodsmith_media::silence::SilenceResult;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    let paths = shared.read(|s| s.paths().clone());
    drop(shared);
    // The Mic is silent 0-5 s and 20-60 s of the source: speech 5-20 s.
    let key = project_with_assets().assets[0].cache_key.clone();
    let sil = SilenceResult {
        window: vodsmith_core::time::Ns(50_000_000),
        ranges: vec![
            vodsmith_core::time::Range::new(vodsmith_core::time::Ns::ZERO, secs(5)),
            vodsmith_core::time::Range::new(secs(20), secs(60)),
        ],
        rms_db: vec![],
    };
    CacheDb::open(&paths)
        .unwrap()
        .put_artifact(&Artifact::ready(
            &key,
            ArtifactKind::Silence,
            &AnalysisSettings::default().mic_params().hash(0),
            None,
            Some(sil.encode()),
        ))
        .unwrap();

    let client = connect(&dir).await;
    let (err, v) = call(&client, "trim_ends", json!({ "dry_run": true })).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["applied"], false);
    assert_eq!(v["data"]["head"]["end_ns"], 4_500_000_000i64);
    let rev = v["revision"].as_u64().unwrap();

    let (err, v) = call(&client, "trim_ends", json!({ "lead_in": "-1s" })).await;
    assert!(err);
    assert_eq!(v["error"]["code"], "bad_request", "{v}");

    let (err, v) = call(&client, "trim_ends", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["applied"], true);
    assert!(v["revision"].as_u64().unwrap() > rev);
    let (_, st) = call(&client, "project_status", json!({})).await;
    assert_eq!(st["data"]["duration_ns"], 16_500_000_000i64, "{st}");
    client.cancel().await.unwrap();
}

/// `set_track_roles` lists, changes the mic as the agent (one undo
/// step), and refuses bad input, with no editor running.
#[tokio::test]
async fn set_track_roles_lists_and_changes_the_roles() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    drop(shared);
    let client = connect(&dir).await;

    let (err, v) = call(&client, "set_track_roles", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["applied"], false);
    assert_eq!(v["data"]["assets"][0]["tracks"][0]["role"], "mic");
    let rev = v["revision"].as_u64().unwrap();

    let (err, v) = call(
        &client,
        "set_track_roles",
        json!({ "set": [{ "track": 3, "role": "mic" }] }),
    )
    .await;
    assert!(err);
    assert_eq!(v["error"]["code"], "bad_request", "{v}");

    let (err, v) = call(
        &client,
        "set_track_roles",
        json!({ "asset": "a5", "set": [
            { "track": 1, "role": "game" }, { "track": 2, "role": "mic" } ] }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["applied"], true);
    assert_eq!(v["data"]["mic_changed"], true);
    assert_eq!(v["data"]["assets"][0]["tracks"][1]["role"], "mic");
    assert_eq!(v["revision"].as_u64().unwrap(), rev + 1, "one step");
    client.cancel().await.unwrap();

    // It was saved, as the agent.
    let s = ProjectSession::open(&dir).unwrap();
    let a = s.project().assets[0].clone();
    assert_eq!(a.audio[1].role, vodsmith_core::model::AudioRole::Mic);
    assert_eq!(s.stack().entries().last().unwrap().author, Author::Agent);
}

/// `apply_gain_preset` lists the presets, multiplies a clip's gain
/// as the agent in one undo step, and refuses bad input.
#[tokio::test]
async fn apply_gain_preset_lists_and_applies() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    drop(shared);
    let client = connect(&dir).await;

    let (err, v) = call(&client, "apply_gain_preset", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["applied"], false);
    assert_eq!(v["data"]["presets"][0]["name"], "Lower music");
    assert_eq!(v["data"]["presets"][0]["text"], "-5.19 dB / -45 %");
    let rev = v["revision"].as_u64().unwrap();

    // A video clip has no volume; an unknown preset is refused.
    for args in [
        json!({ "preset": "Lower music", "clips": ["c10"] }),
        json!({ "preset": "Nope", "clips": ["c12"] }),
    ] {
        let (err, v) = call(&client, "apply_gain_preset", args).await;
        assert!(err, "{v}");
        assert_eq!(v["error"]["code"], "bad_request", "{v}");
    }

    for _ in 0..2 {
        let (err, v) = call(
            &client,
            "apply_gain_preset",
            json!({ "preset": "Lower music", "clips": ["c12"] }),
        )
        .await;
        assert!(!err, "{v}");
        assert_eq!(v["data"]["applied"], true);
    }
    client.cancel().await.unwrap();

    let s = ProjectSession::open(&dir).unwrap();
    assert_eq!(s.revision(), rev + 2, "one step each");
    let g = s
        .project()
        .clip(vodsmith_core::model::ClipId(12))
        .unwrap()
        .gain;
    assert!((g - 0.3025).abs() < 1e-12);
    assert_eq!(s.stack().entries().last().unwrap().author, Author::Agent);
}

/// `set_speed` plays a clip at 4x as the agent in one undo step,
/// the clips after it move up, and bad input is refused.
#[tokio::test]
async fn set_speed_changes_a_clip_as_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    drop(shared);
    let client = connect(&dir).await;

    for args in [
        json!({ "speed": "17x", "clips": ["c10"] }),
        json!({ "speed": "4x" }),
    ] {
        let (err, v) = call(&client, "set_speed", args).await;
        assert!(err, "{v}");
        assert_eq!(v["error"]["code"], "bad_request", "{v}");
    }
    let (err, v) = call(
        &client,
        "set_speed",
        json!({ "speed": "4x", "clips": ["c99"] }),
    )
    .await;
    assert!(err, "{v}");
    assert_eq!(v["error"]["code"], "edit_rejected", "{v}");
    let (err, v) = call(
        &client,
        "set_speed",
        json!({ "speed": "4x", "clips": ["c10"] }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["changes"][0], "c10: 4x, 30.000 s -> 7.500 s");
    let rev = v["revision"].as_u64().unwrap();
    client.cancel().await.unwrap();

    let s = ProjectSession::open(&dir).unwrap();
    assert_eq!(s.revision(), rev);
    let p = s.project();
    assert_eq!(
        p.clip(vodsmith_core::model::ClipId(10)).unwrap().duration,
        secs(0) + vodsmith_core::time::Ns(7_500_000_000)
    );
    assert_eq!(
        p.clip(vodsmith_core::model::ClipId(11))
            .unwrap()
            .timeline_start,
        vodsmith_core::time::Ns(7_500_000_000)
    );
    assert_eq!(s.stack().entries().last().unwrap().author, Author::Agent);
}

/// `set_audio_cut` makes an L cut as the agent in one undo step and
/// refuses clips without linked audio.
#[tokio::test]
async fn set_audio_cut_makes_an_l_cut_as_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    // Link the 30 s video clip c10 to its audio c12.
    shared
        .execute(
            EditCommand::Link {
                ids: vec![
                    vodsmith_core::model::ClipId(10),
                    vodsmith_core::model::ClipId(12),
                ],
            },
            Author::User,
            None,
            None,
        )
        .unwrap();
    drop(shared);
    let client = connect(&dir).await;

    for args in [
        json!({ "clips": ["c10"] }),
        json!({ "tail": "1s" }),
        json!({ "clips": ["c11"], "tail": "1s" }),
    ] {
        let (err, v) = call(&client, "set_audio_cut", args).await;
        assert!(err, "{v}");
        assert_eq!(v["error"]["code"], "bad_request", "{v}");
    }
    let (err, v) = call(
        &client,
        "set_audio_cut",
        json!({ "clips": ["c10"], "tail": "1s" }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["clips"][0], "c12: lead 0.000 s, tail 1.000 s");
    let rev = v["revision"].as_u64().unwrap();
    client.cancel().await.unwrap();

    let s = ProjectSession::open(&dir).unwrap();
    assert_eq!(s.revision(), rev);
    let a = s
        .project()
        .clip(vodsmith_core::model::ClipId(12))
        .unwrap()
        .clone();
    assert_eq!(a.duration, secs(31));
    assert_eq!(a.jl.tail, secs(1));
    assert_eq!(s.stack().entries().last().unwrap().author, Author::Agent);
}

/// The effect tools list the kinds from the registry, add, edit,
/// key, move and remove an effect as the agent, and refuse bad input with the
/// schema in the message.
#[tokio::test]
async fn effect_tools_edit_as_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    drop(shared);
    let client = connect(&dir).await;

    let (err, v) = call(&client, "list_effect_kinds", json!({})).await;
    assert!(!err, "{v}");
    let kinds = v["data"]["kinds"].as_array().unwrap();
    assert_eq!(kinds.len(), vodsmith_core::effect::EffectKind::ALL.len());
    let gain = kinds.iter().find(|k| k["name"] == "gain").unwrap();
    assert_eq!(gain["params"][0]["max"], 4.0);

    // Bad kind, bad parameter, out of range, wrong track kind: all with the schema.
    for (args, want) in [
        (json!({ "kind": "wobble", "clip": "c12" }), "gain"),
        (
            json!({ "kind": "gain", "clip": "c12", "set": { "volume": 1.0 } }),
            "gain 0..4",
        ),
        (
            json!({ "kind": "gain", "clip": "c12", "set": { "gain": 9.0 } }),
            "gain 0..4",
        ),
        (json!({ "kind": "gain", "clip": "c10" }), "audio"),
        (json!({ "kind": "gain" }), "clip"),
    ] {
        let (err, v) = call(&client, "add_effect", args.clone()).await;
        assert!(err, "{args}: {v}");
        assert_eq!(v["error"]["code"], "bad_request", "{v}");
        let m = v["error"]["message"].as_str().unwrap();
        assert!(m.contains(want), "{args}: {m}");
    }

    let (err, v) = call(
        &client,
        "add_effect",
        json!({ "kind": "gain", "clip": "c12", "set": { "gain": 0.5 } }),
    )
    .await;
    assert!(!err, "{v}");
    let id = v["data"]["effect"].as_str().unwrap().to_string();
    let rev = v["revision"].as_u64().unwrap();

    let (err, v) = call(
        &client,
        "edit_effect",
        json!({ "id": id, "enabled": false }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(
        &client,
        "set_effect_keys",
        json!({ "id": id, "keys": [
            { "param": "gain", "at": "10s", "value": 1.0 },
            { "param": "gain", "at": "12s", "value": 0.0 },
        ] }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(
        &client,
        "set_effect_keys",
        json!({ "id": id, "keys": [{ "param": "gain", "at": "99s", "value": 1.0 }] }),
    )
    .await;
    assert!(err, "{v}");

    let (err, v) = call(&client, "list_effects", json!({ "clip": "c12" })).await;
    assert!(!err, "{v}");
    let e = &v["data"]["effects"][0];
    assert_eq!(e["id"], id.as_str());
    assert_eq!(e["enabled"], false);
    assert_eq!(e["keys"][0]["keys"][1]["at_ns"], 12_000_000_000i64);

    let (err, v) = call(&client, "move_effect", json!({ "id": id, "index": 0 })).await;
    assert!(err, "already first: {v}");
    let (err, v) = call(&client, "remove_effect", json!({ "id": id })).await;
    assert!(!err, "{v}");
    client.cancel().await.unwrap();

    let s = ProjectSession::open(&dir).unwrap();
    assert!(s.project().effects.is_empty());
    assert_eq!(s.revision(), rev + 3, "edit, keys, remove");
    assert_eq!(s.stack().entries().last().unwrap().author, Author::Agent);
}

#[tokio::test]
async fn effect_tools_proxy_to_the_running_app() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    let server = ApiServer::start(
        &tokio::runtime::Handle::current(),
        shared.clone(),
        &ApiConfig::default(),
    )
    .unwrap();
    let mut changes = shared.subscribe();
    let client = connect(&dir).await;
    let (err, v) = call(
        &client,
        "add_effect",
        json!({ "kind": "gain", "track": "t3", "set": { "gain": 0.7 } }),
    )
    .await;
    assert!(!err, "{v}");
    let c = changes.recv().await.unwrap();
    assert_eq!(c.author, Author::Agent);
    assert_eq!(shared.snapshot().effects.len(), 1);
    assert_eq!(
        v["data"]["effect"],
        shared.snapshot().effects[0].id.to_string()
    );
    let (err, v) = call(&client, "list_effects", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["effects"][0]["owner"], "t3");
    let (err, v) = call(
        &client,
        "add_effect",
        json!({ "kind": "wobble", "track": "t3" }),
    )
    .await;
    assert!(err, "{v}");
    assert_eq!(v["error"]["code"], "bad_request");
    client.cancel().await.unwrap();
    drop(server);
}

#[tokio::test]
async fn set_track_roles_proxies_to_the_running_app() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    let server = ApiServer::start(
        &tokio::runtime::Handle::current(),
        shared.clone(),
        &ApiConfig::default(),
    )
    .unwrap();
    let mut changes = shared.subscribe();
    let client = connect(&dir).await;
    let (err, v) = call(
        &client,
        "set_track_roles",
        json!({ "set": [{ "track": 1, "role": "music" }] }),
    )
    .await;
    assert!(!err, "{v}");
    let c = changes.recv().await.unwrap();
    assert_eq!(c.author, Author::Agent);
    assert_eq!(
        shared.snapshot().assets[0].audio[0].role,
        vodsmith_core::model::AudioRole::Music
    );
    // Errors keep their code through the proxy.
    let (err, v) = call(
        &client,
        "set_track_roles",
        json!({ "set": [{ "track": 1, "role": "music" }] }),
    )
    .await;
    assert!(err, "{v}");
    client.cancel().await.unwrap();
    drop(server);
}

#[tokio::test]
async fn transition_and_fade_tools_edit_as_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    seed(&SharedSession::new(
        ProjectSession::create(&dir, settings()).unwrap(),
    ));
    let client = connect(&dir).await;

    // No cut near 12 s: the error names the nearest cuts.
    let (err, v) = call(&client, "add_transition", json!({ "at": "12s" })).await;
    assert!(err, "{v}");
    assert_eq!(v["error"]["code"], "bad_request");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("nearest cuts")
    );

    let (err, v) = call(
        &client,
        "add_transition",
        json!({ "at": "30s", "kind": "dissolve", "duration": "2s" }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(&client, "timeline_summary", json!({})).await;
    assert!(!err, "{v}");
    let t = &v["data"]["transitions"][0];
    assert_eq!(
        (t["left"].as_str(), t["right"].as_str()),
        (Some("c10"), Some("c11"))
    );
    assert_eq!(t["kind"], "dissolve");
    assert_eq!(t["duration_ns"], 2_000_000_000i64);
    assert_eq!(t["left_handle_ns"], 30_000_000_000i64);
    let id = t["id"].as_str().unwrap().to_string();
    let (_, st) = call(&client, "project_status", json!({})).await;
    assert_eq!(st["data"]["transition_count"], 1);

    let (err, v) = call(
        &client,
        "set_transition",
        json!({ "id": id, "kind": "dip_to_black", "duration": "1s" }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(
        &client,
        "set_clip_fades",
        json!({ "clip": "c11", "fade_out": "3s" }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(
        &client,
        "set_clip_fades",
        json!({ "clip": "c12", "fade_in": "1s" }),
    )
    .await;
    assert!(err, "{v}");
    let (err, v) = call(&client, "remove_transition", json!({ "id": "x99" })).await;
    assert!(err, "{v}");
    assert_eq!(v["error"]["code"], "not_found");
    let (err, v) = call(&client, "remove_transition", json!({ "id": id })).await;
    assert!(!err, "{v}");
    client.cancel().await.unwrap();

    let session = ProjectSession::open(&dir).unwrap();
    let p = session.project();
    assert!(p.transitions.is_empty());
    assert_eq!(p.clip("c11".parse().unwrap()).unwrap().fade_out, secs(3));
    let agent = session
        .stack()
        .entries()
        .iter()
        .filter(|e| e.author == Author::Agent)
        .count();
    assert_eq!(agent, 4, "add, set, fades, remove");
}

#[tokio::test]
async fn transition_tools_proxy_to_the_running_app() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    let server = ApiServer::start(
        &tokio::runtime::Handle::current(),
        shared.clone(),
        &ApiConfig::default(),
    )
    .unwrap();
    let mut changes = shared.subscribe();
    let client = connect(&dir).await;
    let (err, v) = call(
        &client,
        "add_transition",
        json!({ "at": "30s", "kind": "dip" }),
    )
    .await;
    assert!(!err, "{v}");
    let c = changes.recv().await.unwrap();
    assert_eq!(c.author, Author::Agent);
    assert_eq!(shared.snapshot().transitions.len(), 1);
    let (err, v) = call(&client, "add_transition", json!({ "at": "12s" })).await;
    assert!(err);
    assert_eq!(v["error"]["code"], "bad_request");
    client.cancel().await.unwrap();
    drop(server);
}

// ----- `vodsmith mcp` with no project: follow the editor -----

/// The environment of a hermetic `vodsmith mcp`: every per-user directory is a
/// temp dir, so neither the user's live file nor their config is touched.
struct Home {
    _tmp: tempfile::TempDir,
    runtime: std::path::PathBuf,
    config: std::path::PathBuf,
    library: std::path::PathBuf,
    /// A directory with no project in or above it.
    cwd: std::path::PathBuf,
}

impl Home {
    fn new() -> Home {
        let tmp = tempfile::tempdir().unwrap();
        let sub = |n: &str| {
            let p = tmp.path().join(n);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        Home {
            runtime: sub("runtime"),
            config: sub("config"),
            library: sub("library"),
            cwd: sub("elsewhere"),
            _tmp: tmp,
        }
    }

    fn live_file(&self) -> std::path::PathBuf {
        self.runtime.join("vodsmith").join("live.json")
    }

    async fn connect(&self) -> Client {
        let cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_vodsmith")).configure(|c| {
            common::isolate(c.as_std_mut());
            c.arg("mcp");
            c.env("XDG_RUNTIME_DIR", &self.runtime)
                .env("XDG_CONFIG_HOME", &self.config)
                .env("VODSMITH_CONFIG_DIR", &self.config)
                .env("VODSMITH_LIBRARY_DIR", &self.library)
                .current_dir(&self.cwd);
        });
        ().serve(TokioChildProcess::new(cmd).unwrap())
            .await
            .unwrap()
    }
}

/// An "editor" with one episode open: its API plus the live file naming it.
fn open_in_editor(
    home: &Home,
    dir: &std::path::Path,
) -> (SharedSession, ApiServer, vodsmith_api::live::LiveFile) {
    let shared = SharedSession::new(ProjectSession::create(dir, settings()).unwrap());
    seed(&shared);
    let server = ApiServer::start(
        &tokio::runtime::Handle::current(),
        shared.clone(),
        &ApiConfig::default(),
    )
    .unwrap();
    let live = vodsmith_api::live::LiveFile::at(home.live_file());
    live.publish(
        server.port(),
        dir.join(".vodsmith").join("api-token"),
        dir.to_path_buf(),
    );
    (shared, server, live)
}

#[tokio::test]
async fn follows_the_episode_open_in_the_editor() {
    let home = Home::new();
    let eps = tempfile::tempdir().unwrap();
    let (dir_a, dir_b) = (eps.path().join("a"), eps.path().join("b"));
    let (shared_a, server_a, _live) = open_in_editor(&home, &dir_a);

    // Started from an unrelated directory, with no --project. The editor
    // shows the agent as connected before any tool is called.
    assert_eq!(
        shared_a.agent_presence(),
        vodsmith_api::AgentPresence::Disconnected
    );
    let client = home.connect().await;
    assert!(shows_connected(&shared_a).await, "a heartbeat on connect");
    let (err, v) = call(&client, "project_status", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["episode"], dir_a.display().to_string());
    call(&client, "add_marker", json!({ "at": "5s", "name": "on a" })).await;
    assert_eq!(shared_a.snapshot().markers.len(), 1);
    // The release date and the summary, through the editor.
    let (err, v) = call(
        &client,
        "set_release_date",
        json!({ "date": "2026-11-01 18:00" }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(&client, "set_release_date", json!({ "date": "soon" })).await;
    assert!(err, "{v}");
    let (err, v) = call(
        &client,
        "set_summary",
        json!({ "text": "We hunt the wurm." }),
    )
    .await;
    assert!(!err, "{v}");
    let (_, v) = call(&client, "get_episode", json!({})).await;
    assert_eq!(v["data"]["release_date"], "2026-11-01 18:00", "{v}");
    assert_eq!(v["data"]["summary"], "We hunt the wurm.", "{v}");
    // Into the description, twice: the second time it is there already
    // (that once refused the summary too).
    for _ in 0..2 {
        let (err, v) = call(
            &client,
            "set_summary",
            json!({ "text": "We hunt the wurm.", "to_description": true }),
        )
        .await;
        assert!(!err, "{v}");
    }
    assert!(
        shared_a
            .snapshot()
            .metadata
            .description
            .starts_with("We hunt the wurm.")
    );
    // set_episode_info through the editor, with a description that already
    // starts with the summary: every field lands.
    let (err, v) = call(
        &client,
        "set_episode_info",
        json!({ "episode": dir_a, "summary": "Wurm hunt.",
                "description": "Wurm hunt.\n\nLinks: https://example.com", "tags": ["eq"] }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["via"], "editor", "{v}");
    let m = shared_a.snapshot().metadata.clone();
    assert_eq!(m.summary.as_deref(), Some("Wurm hunt."));
    assert_eq!(m.description, "Wurm hunt.\n\nLinks: https://example.com");
    assert_eq!(m.tags, ["eq"]);

    // The user switches episodes: the old one closes, the new one opens.
    drop(server_a);
    let (shared_b, _server_b, _live_b) = open_in_editor(&home, &dir_b);
    let (err, v) = call(&client, "project_status", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["episode"], dir_b.display().to_string());
    call(&client, "add_marker", json!({ "at": "7s", "name": "on b" })).await;
    assert_eq!(shared_b.snapshot().markers.len(), 1);
    assert_eq!(shared_a.snapshot().markers.len(), 1, "a was left alone");

    // The editor closes the episode: calls say so instead of hanging.
    vodsmith_api::live::LiveFile::at(home.live_file()).clear();
    let (err, v) = call(&client, "project_status", json!({})).await;
    assert!(err);
    assert_eq!(v["error"]["code"], "app_unreachable");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no episode is open"),
        "{v}"
    );
}

/// Waits up to 6 s for `shared` to show the agent as connected (or working).
async fn shows_connected(shared: &SharedSession) -> bool {
    for _ in 0..60 {
        if shared.agent_presence() != vodsmith_api::AgentPresence::Disconnected {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

/// Connected while the editor was on the library page, the agent
/// shows in an episode opened later, without calling a tool, and only as
/// connected, not working.
#[tokio::test]
async fn an_episode_opened_after_connecting_shows_the_agent() {
    let home = Home::new();
    let client = home.connect().await;
    let eps = tempfile::tempdir().unwrap();
    let (shared, _server, _live) = open_in_editor(&home, &eps.path().join("ep"));
    assert!(shows_connected(&shared).await, "the heartbeat found it");
    assert_eq!(
        shared.agent_presence(),
        vodsmith_api::AgentPresence::Connected,
        "a heartbeat is not work"
    );
    client.cancel().await.unwrap();
}

/// With no editor at all the server still starts; the episode tools
/// say what to open.
#[tokio::test]
async fn no_editor_is_a_clear_error() {
    let home = Home::new();
    let client = home.connect().await;
    let (err, v) = call(&client, "project_status", json!({})).await;
    assert!(err, "{v}");
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("no episode is open"), "{v}");
    assert!(
        message.contains("create_episode"),
        "names the library tools: {v}"
    );
    // The editor can still see it, through its agent file.
    let agents = home.runtime.join("vodsmith/agents");
    let mut seen = Vec::new();
    for _ in 0..50 {
        seen = vodsmith_api::live::read_agents(&agents);
        if !seen.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(seen.len(), 1, "an agent file in {}", agents.display());
    client.cancel().await.unwrap();
    for _ in 0..50 {
        if vodsmith_api::live::read_agents(&agents).is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        vodsmith_api::live::read_agents(&agents).is_empty(),
        "removed when the agent goes"
    );
}

#[tokio::test]
async fn a_stale_live_file_is_ignored() {
    let home = Home::new();
    std::fs::create_dir_all(home.live_file().parent().unwrap()).unwrap();
    let stale = vodsmith_api::live::LiveInfo {
        pid: u32::MAX - 1,
        port: 9,
        token_path: home.config.join("nope"),
        episode_dir: home.config.clone(),
        started: 0,
    };
    std::fs::write(home.live_file(), serde_json::to_vec(&stale).unwrap()).unwrap();
    let client = home.connect().await;
    let (err, v) = call(&client, "project_status", json!({})).await;
    assert!(err, "{v}");
    assert!(
        v["error"]["message"]
            .to_string()
            .contains("no episode is open"),
        "{v}"
    );
}

/// A short test recording (video and one audio stream); false when ffmpeg
/// is missing.
fn make_video(path: &std::path::Path, secs: u32) -> bool {
    std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=size=640x360:rate=60:duration={secs}"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency=440:duration={secs}"))
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .arg(path)
        .status()
        .is_ok_and(|s| s.success())
}

/// The library tools work with no editor running: a series, then an
/// episode set up from two recordings, which the library then lists.
#[tokio::test]
async fn the_library_tools_set_up_a_series_and_an_episode() {
    let home = Home::new();
    let client = home.connect().await;

    let (err, v) = call(&client, "list_series", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"].as_array().unwrap().len(), 0, "{v}");
    assert!(v.get("revision").is_none(), "no project, no revision: {v}");

    let (err, v) = call(
        &client,
        "create_series",
        json!({ "id": "nome", "name": "Nome", "game": "eq", "last_episode": 6,
                "title_pattern": "{series} #{ep} - {subtitle}" }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["next_episode"], 7, "{v}");
    let (err, v) = call(
        &client,
        "create_series",
        json!({ "id": "nome", "name": "Again" }),
    )
    .await;
    assert!(err, "a taken id is refused: {v}");
    // Keyword lists, global and the series' own.
    let (err, v) = call(&client, "set_keywords", json!({ "add": ["Wurm", "oh no"] })).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["global"], json!(["Wurm", "oh no"]), "{v}");
    let (err, v) = call(
        &client,
        "set_keywords",
        json!({ "series": "nome", "add": ["Nagafen"], "remove": ["x"] }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(
        v["data"]["series"][0]["keywords"],
        json!(["Nagafen"]),
        "{v}"
    );
    let (err, v) = call(&client, "set_keywords", json!({ "remove": ["WURM"] })).await;
    assert!(!err, "{v}");
    let (_, v) = call(&client, "list_keywords", json!({})).await;
    assert_eq!(v["data"]["global"], json!(["oh no"]), "{v}");
    let (err, v) = call(
        &client,
        "set_keywords",
        json!({ "series": "nope", "add": ["a"] }),
    )
    .await;
    assert!(err, "{v}");
    // Default descriptions, global and the series' own.
    let (err, v) = call(
        &client,
        "set_description_defaults",
        json!({ "text": "Thanks for watching!", "tags": ["gaming"] }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["global"]["text"], "Thanks for watching!", "{v}");
    let (err, v) = call(
        &client,
        "set_description_defaults",
        json!({ "series": "nome", "text": "{series} playlist", "tags": ["eq", "EQ"] }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["series"][0]["text"], "{series} playlist", "{v}");
    assert_eq!(v["data"]["series"][0]["tags"], json!(["eq"]), "{v}");
    let (_, v) = call(&client, "description_defaults", json!({})).await;
    assert_eq!(v["data"]["global"]["tags"], json!(["gaming"]), "{v}");
    let (err, v) = call(&client, "set_description_defaults", json!({})).await;
    assert!(err, "nothing to change: {v}");
    let (err, v) = call(
        &client,
        "create_series",
        json!({ "id": "Bad Id", "name": "x" }),
    )
    .await;
    assert!(err, "{v}");
    assert_eq!(v["error"]["code"], "bad_request", "{v}");

    // A missing file is refused before anything is made.
    let (err, v) = call(
        &client,
        "create_episode",
        json!({ "series": "nome", "recordings": ["/nonexistent/a.mkv"] }),
    )
    .await;
    assert!(err, "{v}");
    let (_, v) = call(&client, "list_episodes", json!({ "series": "nome" })).await;
    assert_eq!(
        v["data"].as_array().unwrap().len(),
        0,
        "nothing was made: {v}"
    );

    let media = home.cwd.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let (a, b) = (media.join("part 1.mp4"), media.join("part 2.mp4"));
    if !make_video(&a, 2) || !make_video(&b, 1) {
        eprintln!("skipping the episode half: no ffmpeg");
        return;
    }
    let (err, v) = call(
        &client,
        "create_episode",
        json!({ "series": "nome", "subtitle": "The Hole",
                "recordings": [a.display().to_string(), b.display().to_string()],
                "roles": ["mix"] }),
    )
    .await;
    assert!(!err, "{v}");
    let d = &v["data"];
    assert_eq!(d["episode"], 7, "{v}");
    assert_eq!(d["title"], "Nome #7 - The Hole", "{v}");
    assert_eq!(d["files"].as_array().unwrap().len(), 2, "{v}");
    assert!(
        d["files"][1]["start_ns"].as_i64().unwrap() >= 2_000_000_000,
        "{v}"
    );
    let path = std::path::PathBuf::from(d["path"].as_str().unwrap());
    assert!(path.starts_with(home.library.join("nome/episodes")), "{v}");
    let p = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&path)).unwrap();
    assert_eq!(p.metadata.series.as_deref(), Some("nome"));
    assert_eq!(p.metadata.episode, Some(7));
    assert_eq!(p.assets.len(), 2);

    let (err, v) = call(&client, "list_episodes", json!({ "series": "nome" })).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"][0]["episode"], 7, "{v}");
    assert_eq!(v["data"][0]["recordings"], 2, "{v}");
    let (_, v) = call(&client, "list_series", json!({})).await;
    assert_eq!(v["data"][0]["next_episode"], 8, "{v}");
    let (err, v) = call(&client, "list_episodes", json!({ "series": "nope" })).await;
    assert!(err, "{v}");

    // Its editing copies are made in the background, unopened.
    let mut state = Value::Null;
    for _ in 0..300 {
        let (err, v) = call(&client, "library_jobs", json!({})).await;
        assert!(!err, "{v}");
        state = v["data"][0].clone();
        if state["state"] == "ready" || state["state"] == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(state["state"], "ready", "{state}");
    assert_eq!(state["path"], path.display().to_string());
    let proxies = vodsmith_core::io::ProjectPaths::new(&path).proxies_dir();
    assert!(
        std::fs::read_dir(&proxies).is_ok_and(|mut d| d.next().is_some()),
        "proxies in {}",
        proxies.display()
    );
    assert!(
        !path.join(".vodsmith/prepare.claim").exists(),
        "claim released"
    );
    // "Ready" means done: nothing left to make (it once said ready while the
    // jobs were still being queued, and released its claim).
    let pp = vodsmith_core::io::ProjectPaths::new(&path);
    let p = vodsmith_core::io::load(&pp).unwrap();
    let missing = vodsmith_media::ingest::missing_media(&p, &pp);
    assert!(missing.is_empty(), "{missing:?}");
    let saved = vodsmith_media::jobs::read_saved(&pp.jobs_file()).unwrap();
    assert!(saved.is_empty(), "{saved:?}");
    // Asking again finds nothing left to do.
    let (err, v) = call(
        &client,
        "prepare_episodes",
        json!({ "episodes": [path.display().to_string()] }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(
        &client,
        "prepare_episodes",
        json!({ "episodes": ["/nope"] }),
    )
    .await;
    assert!(err, "{v}");
}

/// The shorts tools add, crop, edit and remove as the agent, and
/// refuse bad input, with no editor running.
#[tokio::test]
async fn short_tools_edit_as_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    seed(&SharedSession::new(
        ProjectSession::create(&dir, settings()).unwrap(),
    ));
    let client = connect(&dir).await;

    let (err, v) = call(&client, "list_shorts", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["shorts"].as_array().unwrap().len(), 0);

    // Past the 60 s limit and past the timeline end are refused.
    let (err, v) = call(&client, "add_short", json!({ "start": "0s", "end": "90s" })).await;
    assert!(err, "{v}");
    let (err, v) = call(
        &client,
        "add_short",
        json!({ "start": "20s", "end": "50s" }),
    )
    .await;
    assert!(err, "{v}");
    assert_eq!(v["error"]["code"], "edit_rejected", "{v}");

    let (err, v) = call(
        &client,
        "add_short",
        json!({ "name": "Boss kill", "start": "5s", "end": "25s", "captions": true }),
    )
    .await;
    assert!(!err, "{v}");
    let (_, v) = call(&client, "list_shorts", json!({})).await;
    let id = v["data"]["shorts"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(v["data"]["shorts"][0]["created_by"], "agent");

    let (err, v) = call(
        &client,
        "set_short_crop",
        json!({ "id": id, "keys": [{ "at": "10s", "x": 0.7 }, { "at": "0s", "x": 0.3 }] }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(
        &client,
        "edit_short",
        json!({ "id": id, "name": "Boss", "captions": false, "hide_titles": true }),
    )
    .await;
    assert!(!err, "{v}");
    let (_, v) = call(&client, "list_shorts", json!({})).await;
    let s = &v["data"]["shorts"][0];
    assert_eq!(s["name"], "Boss");
    assert_eq!(s["hide_titles"], true);
    assert!(s["captions"].is_null());
    // Unsorted keys were sorted.
    assert_eq!(s["crop"][0]["at_ns"], 0);
    assert_eq!(s["crop"][1]["at_ns"], 10_000_000_000i64);

    // No log and no transcript: nothing to suggest, and it says why.
    let (err, v) = call(&client, "suggest_shorts", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["suggestions"].as_array().unwrap().len(), 0);
    assert!(
        v["data"]["warnings"]
            .to_string()
            .contains("nothing to score")
    );
    let (err, v) = call(
        &client,
        "accept_short_suggestions",
        json!({ "ids": ["g1"] }),
    )
    .await;
    assert!(err, "{v}");
    assert_eq!(v["error"]["code"], "not_found", "{v}");

    // No renderer without the editor... the stdio server has one of its own,
    // so a short on a missing recording fails with a reason instead.
    let (err, v) = call(&client, "render_short", json!({ "id": id })).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["state"], "failed", "{v}");
    assert!(v["data"]["error"].is_string());

    let (err, v) = call(&client, "remove_short", json!({ "id": id })).await;
    assert!(!err, "{v}");
    client.cancel().await.unwrap();

    let s = ProjectSession::open(&dir).unwrap();
    assert!(s.project().shorts.is_empty());
    assert_eq!(s.stack().entries().last().unwrap().author, Author::Agent);
}

/// With an editor running the tools go to it: suggestions it holds
/// are accepted (the editor sees the short live) and a render is queued on
/// its job queue.
#[tokio::test]
async fn short_tools_proxy_to_the_running_app() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    let export = tmp.path().join("exports");
    let renderer: vodsmith_media::shorts::ShortRenderer = std::sync::Arc::new(|req, ctx| {
        ctx.progress(0.5, "fake");
        std::fs::create_dir_all(req.out.parent().unwrap()).unwrap();
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=blue:s=64x64:d=2:r=10")
            .args(["-pix_fmt", "yuv420p"])
            .arg(&req.out)
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            Ok(())
        } else {
            Err(vodsmith_media::jobs::JobError::Failed("no ffmpeg".into()))
        }
    });
    let have_ffmpeg = std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok();
    let ex = export.clone();
    let config = ApiConfig {
        jobs: Some(vodsmith_media::jobs::JobQueue::new(
            tokio::runtime::Handle::current(),
            None,
        )),
        short_render: Some(vodsmith_api::ShortRenderHook {
            renderer,
            export_dir: std::sync::Arc::new(move |_| ex.clone()),
        }),
        ..ApiConfig::default()
    };
    let server =
        ApiServer::start(&tokio::runtime::Handle::current(), shared.clone(), &config).unwrap();
    let mut changes = shared.subscribe();
    let client = connect(&dir).await;

    shared.replace_short_suggestions(
        vec![vodsmith_media::highlights::Highlight {
            range: vodsmith_core::time::Range::new(secs(2), secs(22)),
            score: 6.0,
            reason: "1 death".into(),
        }],
        shared.revision(),
    );
    let (err, v) = call(&client, "list_shorts", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["suggestions"][0]["reason"], "1 death");
    let (err, v) = call(&client, "accept_short_suggestions", json!({ "all": true })).await;
    assert!(!err, "{v}");
    let c = changes.recv().await.unwrap();
    assert_eq!(c.author, Author::Agent);
    assert_eq!(shared.snapshot().shorts.len(), 1);
    let id = shared.snapshot().shorts[0].id.to_string();

    let (err, v) = call(&client, "render_short", json!({ "id": id, "wait": true })).await;
    assert!(!err, "{v}");
    assert_eq!(
        v["data"]["state"],
        if have_ffmpeg { "done" } else { "failed" },
        "{v}"
    );
    assert!(
        v["data"]["video"]
            .as_str()
            .unwrap()
            .starts_with(export.to_str().unwrap())
    );
    client.cancel().await.unwrap();
    drop(server);
}

/// `get_thumbnail_layout` and `render_thumbnail` over MCP, on a
/// temp series library with the project in the series folder.
#[tokio::test]
async fn thumbnail_layout_tools_describe_and_render() {
    use vodsmith_core::series::Series;
    use vodsmith_core::thumblayout::{AssetRef, Preset};
    use vodsmith_media::series::SeriesList;

    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    let (config, runtime) = (tmp.path().join("config"), tmp.path().join("runtime"));
    for d in [&config, &runtime] {
        std::fs::create_dir_all(d).unwrap();
    }
    let mut list = SeriesList::load_from(&lib).unwrap();
    for (id, layout) in [
        (
            "brightvale",
            Some(Preset::Clean.build(AssetRef::Font("F.ttf".into()))),
        ),
        ("plain", None),
    ] {
        list.add(Series {
            id: id.into(),
            name: id.into(),
            thumbnail_layout: layout,
            ..Default::default()
        })
        .unwrap();
    }
    let open = |id: &str| {
        let dir = list.dir_of(id).unwrap().join("ep001");
        let mut s = ProjectSession::create(&dir, settings()).unwrap();
        s.execute(
            EditCommand::SetEpisode {
                series: Some(id.into()),
                episode: Some(4),
                subtitle: None,
            },
            Author::User,
            None,
            None,
        )
        .unwrap();
        dir
    };
    let (with, without) = (open("brightvale"), open("plain"));
    let start = |dir: std::path::PathBuf| {
        let (lib, config, runtime) = (lib.clone(), config.clone(), runtime.clone());
        async move {
            let cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_vodsmith")).configure(|c| {
                common::isolate(c.as_std_mut());
                c.arg("mcp").arg("-p").arg(&dir);
                c.env("XDG_RUNTIME_DIR", &runtime)
                    .env("XDG_CONFIG_HOME", &config)
                    .env("VODSMITH_CONFIG_DIR", &config)
                    .env("VODSMITH_LIBRARY_DIR", &lib);
            });
            ().serve(TokioChildProcess::new(cmd).unwrap())
                .await
                .unwrap()
        }
    };

    // No layout: says so, and the render takes the Krita route (which needs
    // the frame).
    let client = start(without).await;
    let (err, v) = call(&client, "get_thumbnail_layout", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["has_layout"], false, "{v}");
    let (err, v) = call(&client, "render_thumbnail", json!({})).await;
    assert!(err && v["error"]["code"] == "bad_request", "{v}");
    let (err, v) = call(&client, "render_thumbnail", json!({ "route": "layout" })).await;
    assert!(
        err && v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no thumbnail layout"),
        "{v}"
    );
    client.cancel().await.unwrap();

    // A layout: described, then rendered.
    let client = start(with.clone()).await;
    let (err, v) = call(&client, "get_thumbnail_layout", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["has_layout"], true, "{v}");
    assert_eq!(v["data"]["preset"], "clean");
    assert_eq!(v["data"]["slots"][0]["kind"], "frame");
    let frame = tmp.path().join("f.png");
    image::RgbaImage::from_pixel(64, 36, image::Rgba([10, 200, 90, 255]))
        .save(&frame)
        .unwrap();
    let (err, v) = call(
        &client,
        "render_thumbnail",
        json!({ "frame": frame, "title": "Boss" }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["route"], "layout");
    let jpg = with.join("thumbnails/brightvale_ep04.jpg");
    assert!(jpg.is_file());
    assert_eq!(v["data"]["jpg"]["path"], jpg.display().to_string());
    assert_eq!(
        SeriesList::load_from(&lib)
            .unwrap()
            .get("brightvale")
            .unwrap()
            .last_episode,
        4
    );
    client.cancel().await.unwrap();
}

/// `punch_in` zooms a clip as the agent in one undo step, the keys
/// are the ones of a punch-in on the clip's zoom effect, and the generic
/// effect tools see the same effect.
#[tokio::test]
async fn punch_in_zooms_a_clip_as_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    let shared = SharedSession::new(ProjectSession::create(&dir, settings()).unwrap());
    seed(&shared);
    drop(shared);
    let client = connect(&dir).await;

    for args in [
        json!({ "at": "5s", "scale": 1.0 }),
        json!({ "at": "5s", "cx": 3.0 }),
        json!({ "at": "9999s" }),
    ] {
        let (err, v) = call(&client, "punch_in", args).await;
        assert!(err, "{v}");
    }
    let (err, v) = call(
        &client,
        "punch_in",
        json!({ "at": "5s", "scale": 1.5, "cx": 0.2, "cy": 0.8, "duration": "2s" }),
    )
    .await;
    assert!(!err, "{v}");
    let rev = v["revision"].as_u64().unwrap();
    let (err, v) = call(&client, "list_effects", json!({})).await;
    assert!(!err, "{v}");
    let text = v.to_string();
    assert!(text.contains("zoom"), "{text}");
    // No suggestions without signals: said so, nothing changes.
    let (err, v) = call(&client, "suggest_punch_ins", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["suggestions"].as_array().unwrap().len(), 0, "{v}");
    assert!(!v["data"]["warnings"].as_array().unwrap().is_empty(), "{v}");
    client.cancel().await.unwrap();

    let s = ProjectSession::open(&dir).unwrap();
    assert_eq!(s.revision(), rev);
    let p = s.project();
    assert_eq!(p.effects.len(), 1);
    let keys = p.effects[0]
        .keys_of(vodsmith_core::effect::EffectParam::ZoomScale)
        .unwrap();
    assert_eq!(keys[1].value, 1.5);
    assert_eq!(s.stack().entries().last().unwrap().author, Author::Agent);
}

/// The agent lists the render queue and puts the open project in
/// it; nothing renders. The queue is in a temp config dir.
#[tokio::test]
async fn render_queue_tools_list_and_add() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    drop(ProjectSession::create(&dir, settings()).unwrap());
    let config = tmp.path().join("config");
    let cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_vodsmith")).configure(|c| {
        common::isolate(c.as_std_mut());
        c.arg("mcp")
            .arg("-p")
            .arg(&dir)
            .env("VODSMITH_CONFIG_DIR", &config)
            .env("XDG_CONFIG_HOME", &config)
            .env("VODSMITH_LIBRARY_DIR", tmp.path().join("lib"));
    });
    let client: Client = ().serve(TokioChildProcess::new(cmd).unwrap()).await.unwrap();
    let (err, v) = call(&client, "list_render_queue", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"].as_array().unwrap().len(), 0, "{v}");
    let (err, v) = call(
        &client,
        "add_to_render_queue",
        json!({"preset": "2160p60-h264-crf15", "lufs": -14.0}),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["state"], "waiting", "{v}");
    assert_eq!(v["data"]["request"]["preset"]["name"], "2160p60-h264-crf15");
    let (err, v) = call(&client, "add_to_render_queue", json!({"preset": "nope"})).await;
    assert!(err, "an unknown preset is refused: {v}");
    let (_, v) = call(&client, "list_render_queue", json!({})).await;
    assert_eq!(v["data"].as_array().unwrap().len(), 1, "{v}");
    assert!(config.join("render-queue/queue.json").is_file());
    client.cancel().await.unwrap();
}

/// `add_recordings` puts a file on the episode open in the editor,
/// as the agent, with the roles asked for.
#[tokio::test]
async fn add_recordings_places_a_file_on_the_open_episode() {
    let home = Home::new();
    let eps = tempfile::tempdir().unwrap();
    let dir = eps.path().join("ep");
    let (shared, _server, _live) = open_in_editor(&home, &dir);
    let file = eps.path().join("extra.mp4");
    if !make_video(&file, 1) {
        eprintln!("skipping: no ffmpeg");
        return;
    }
    let client = home.connect().await;
    let assets = shared.snapshot().assets.len();
    let (err, v) = call(
        &client,
        "add_recordings",
        json!({ "recordings": [file.display().to_string()], "roles": ["nope"] }),
    )
    .await;
    assert!(err, "an unknown role is refused: {v}");
    let (err, v) = call(
        &client,
        "add_recordings",
        json!({ "recordings": [file.display().to_string()], "roles": ["game"] }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["files"][0]["roles"][0], "game", "{v}");
    assert_eq!(shared.snapshot().assets.len(), assets + 1);
}

/// After the outro is rendered again, `update_outro` puts the new
/// render on the episodes that have the old one, and a second run finds
/// them current. The episode open in the editor goes through the editor.
#[tokio::test]
async fn update_outro_brings_episodes_up_to_date() {
    let home = Home::new();
    let media = home.cwd.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let rec = media.join("rec.mp4");
    let mut outros = vodsmith_media::outros::OutroList::load_from(&home.library).unwrap();
    outros
        .add(vodsmith_media::outros::Outro {
            id: "members".into(),
            name: "Members".into(),
            series: vec!["nome".into()],
            ..Default::default()
        })
        .unwrap();
    let current = outros.dir_of("members").join("outro.mp4");
    if !make_video(&rec, 2) || !make_video(&current, 1) {
        eprintln!("skipping: no ffmpeg");
        return;
    }
    let client = home.connect().await;
    let (err, v) = call(
        &client,
        "create_series",
        json!({ "id": "nome", "name": "Nome" }),
    )
    .await;
    assert!(!err, "{v}");
    let (err, v) = call(
        &client,
        "create_episode",
        json!({ "series": "nome", "recordings": [rec.display().to_string()], "prepare": false }),
    )
    .await;
    assert!(!err, "{v}");
    assert!(
        v["data"]["notes"].to_string().contains("outro placed"),
        "{v}"
    );
    let ep = v["data"]["path"].as_str().unwrap().to_string();

    let (err, v) = call(&client, "update_outro", json!({ "series": "nome" })).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"][0]["result"], "current", "{v}");

    // The outro is rendered again (a different file at the same path).
    assert!(make_video(&current, 3));
    let (err, v) = call(&client, "update_outro", json!({ "episodes": [ep.clone()] })).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"][0]["result"], "replaced", "{v}");
    let p = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&ep)).unwrap();
    let (_, outro) = vodsmith_media::bookends::current(&p);
    let end = outro
        .iter()
        .filter_map(|c| p.clip(*c))
        .map(|c| c.timeline_end())
        .max();
    assert_eq!(
        end,
        Some(p.timeline_duration()),
        "the outro ends the episode"
    );
    assert!(
        outro
            .iter()
            .filter_map(|c| p.clip(*c))
            .any(|c| c.duration.0 >= 2_900_000_000),
        "the 3 s render is on it"
    );

    // An episode open in the editor (no series here) goes through it.
    let eps = tempfile::tempdir().unwrap();
    let open = eps.path().join("open");
    let (_shared, _server, _live) = open_in_editor(&home, &open);
    let (err, v) = call(
        &client,
        "update_outro",
        json!({ "episodes": [open.display().to_string()] }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"][0]["result"], "skipped", "{v}");
    assert!(
        v["data"][0]["detail"]
            .to_string()
            .contains("not in a series"),
        "{v}"
    );
}

/// `render_outro` renders a library outro in the background and
/// makes it the current outro.mp4; library_jobs follows it.
#[tokio::test]
async fn render_outro_makes_the_current_outro() {
    let home = Home::new();
    let mut outros = vodsmith_media::outros::OutroList::load_from(&home.library).unwrap();
    outros
        .add(vodsmith_media::outros::Outro {
            id: "eq".into(),
            name: "EverQuest".into(),
            ..Default::default()
        })
        .unwrap();
    let dir = outros.dir_of("eq");
    vodsmith_media::outro::create_sized(
        &vodsmith_media::outro::project_of(&dir),
        None,
        (640, 360),
        vodsmith_core::time::FrameRate::new(60, 1),
        &|_| {},
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    let client = home.connect().await;
    let (err, v) = call(&client, "render_outro", json!({ "id": "nope" })).await;
    assert!(err, "{v}");
    let (err, v) = call(&client, "render_outro", json!({ "id": "eq" })).await;
    assert!(!err, "{v}");
    let mut state = Value::Null;
    for _ in 0..600 {
        let (_, v) = call(&client, "library_jobs", json!({})).await;
        state = v["data"][0].clone();
        if state["state"] == "ready" || state["state"] == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(state["state"], "ready", "{state}");
    assert!(dir.join("outro.mp4").is_file());
}

/// A standalone video from recordings, with no editor running.
#[tokio::test]
async fn create_video_makes_a_standalone_video() {
    let home = Home::new();
    let rec = home.cwd.join("clip.mp4");
    if !make_video(&rec, 1) {
        eprintln!("skipping: no ffmpeg");
        return;
    }
    let client = home.connect().await;
    let (err, v) = call(
        &client,
        "create_video",
        json!({ "name": "Raid Night!", "recordings": [rec.display().to_string()], "prepare": false }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["id"], "raid-night", "{v}");
    let dir = home.library.join("videos/raid-night");
    assert_eq!(v["data"]["path"], dir.display().to_string());
    let p = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&dir)).unwrap();
    assert_eq!(p.metadata.title, "Raid Night!");
    assert_eq!(p.metadata.series, None);
    assert_eq!(p.assets.len(), 1);
    let (err, v) = call(&client, "list_videos", json!({})).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"][0]["name"], "Raid Night!", "{v}");
    assert_eq!(v["data"][0]["recordings"], 1, "{v}");
    // A bad file makes nothing.
    let (err, _) = call(
        &client,
        "create_video",
        json!({ "name": "Broken", "recordings": ["/nope.mkv"] }),
    )
    .await;
    assert!(err);
    assert!(!home.library.join("videos/broken").exists());
}

/// With no episode open the agent finds new recordings,
/// names a closed episode, sees where it stands, queues it by series and
/// number, picks the default preset and asks the editor to start the queue
/// and open the episode (refused with no editor; a stub editor answers).
#[tokio::test]
async fn the_library_tools_find_name_queue_and_ask_the_editor() {
    let home = Home::new();
    let client = home.connect().await;
    let (err, v) = call(
        &client,
        "create_series",
        json!({ "id": "soh", "name": "Spirit of Brightvale", "last_episode": 2 }),
    )
    .await;
    assert!(!err, "{v}");
    let media = home.cwd.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let names = ["EQ SOH 3-1", "EQ SOH 3-2", "EQ SOH 4-2", "EQ SOH 4-1"];
    for n in names {
        if !make_video(&media.join(format!("{n}.mp4")), 1) {
            eprintln!("skipping: no ffmpeg");
            return;
        }
    }
    let file = |n: &str| media.join(format!("{n}.mp4")).display().to_string();
    let (err, v) = call(
        &client,
        "create_episode",
        json!({ "series": "soh", "recordings": [file("EQ SOH 3-1"), file("EQ SOH 3-2")],
                "roles": ["mix"], "prepare": false }),
    )
    .await;
    assert!(!err, "{v}");
    let ep = std::path::PathBuf::from(v["data"]["path"].as_str().unwrap());

    // The two unused files, as one episode in order; the folder is the
    // newest episode's.
    let (err, v) = call(&client, "find_new_recordings", json!({})).await;
    assert!(!err, "{v}");
    let d = &v["data"];
    assert_eq!(d["already_used"], 2, "{v}");
    assert_eq!(d["groups"].as_array().unwrap().len(), 1, "{v}");
    let g = &d["groups"][0];
    assert_eq!(g["name"], "EQ SOH 4", "{v}");
    assert_eq!(g["series"], "soh", "from episode 3's recordings: {v}");
    assert_eq!(g["number"], 4, "{v}");
    assert_eq!(g["files"][0]["path"], file("EQ SOH 4-1"), "{v}");
    assert_eq!(g["files"][1]["part"], 2, "{v}");
    assert!(g["files"][0]["seconds"].as_f64().unwrap() > 0.5, "{v}");

    // Name the closed episode: one undo step, written to its folder.
    let (err, v) = call(
        &client,
        "set_episode_info",
        json!({ "episode": ep, "subtitle": "Ogre Camp",
            "tags": ["eq", "druid"], "summary": "Testchar clears the camp." }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["via"], "closed", "{v}");
    assert_eq!(v["data"]["episode"]["subtitle"], "Ogre Camp", "{v}");
    let pp = vodsmith_core::io::ProjectPaths::new(&ep);
    let p = vodsmith_core::io::load(&pp).unwrap();
    assert_eq!(p.metadata.tags, ["eq", "druid"]);
    assert_eq!(
        p.metadata.summary.as_deref(),
        Some("Testchar clears the camp.")
    );
    assert!(p.metadata.description.contains("Testchar clears the camp."));
    let (err, v) = call(&client, "set_episode_info", json!({ "episode": ep })).await;
    assert!(err, "nothing to set: {v}");

    let (err, v) = call(
        &client,
        "episode_status",
        json!({ "series": "soh", "number": 3 }),
    )
    .await;
    assert!(!err, "{v}");
    let s = &v["data"];
    assert_eq!(s["recordings"], 2, "{v}");
    assert_eq!(s["prepared"], false, "prepare: false: {v}");
    assert_eq!(s["missing_copies"], 2, "{v}");
    assert_eq!(s["rendered"], "never", "{v}");
    assert_eq!(s["outro"], "no_outro", "{v}");
    assert_eq!(s["open_in_editor"], false, "{v}");
    assert!(s.get("queued").is_none(), "{v}");
    let (err, v) = call(
        &client,
        "episode_status",
        json!({ "series": "soh", "number": 9 }),
    )
    .await;
    assert!(err, "{v}");

    // Presets: the first is the default until one is chosen.
    let (err, v) = call(&client, "list_presets", json!({})).await;
    assert!(!err, "{v}");
    let presets = v["data"]["presets"].as_array().unwrap().clone();
    assert!(presets.len() > 1, "{v}");
    assert_eq!(v["data"]["default"], presets[0]["name"], "{v}");
    let second = presets[1]["name"].as_str().unwrap().to_string();
    let (err, v) = call(&client, "set_default_preset", json!({ "preset": "nope" })).await;
    assert!(err, "{v}");
    let (err, v) = call(&client, "set_default_preset", json!({ "preset": second })).await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["default"], second, "{v}");

    // Queue it by series and number: the new default preset.
    let (err, v) = call(
        &client,
        "add_to_render_queue",
        json!({ "series": "soh", "number": 3 }),
    )
    .await;
    assert!(!err, "{v}");
    assert_eq!(v["data"]["request"]["preset"]["name"], second, "{v}");
    let (_, v) = call(&client, "render_status", json!({})).await;
    assert_eq!(v["data"]["queue"].as_array().unwrap().len(), 1, "{v}");
    let (_, v) = call(&client, "list_episodes", json!({ "series": "soh" })).await;
    assert_eq!(v["data"][0]["status"]["queued"], "waiting", "{v}");
    assert_eq!(v["data"][0]["status"]["rendered"], "never", "{v}");
    let (_, v) = call(&client, "episode_status", json!({ "episode": ep })).await;
    assert_eq!(v["data"]["queued"]["state"], "waiting", "{v}");

    // No editor: start_render_queue says so and never renders.
    let (err, v) = call(&client, "start_render_queue", json!({})).await;
    assert!(err, "{v}");
    assert!(
        v["error"]["message"].to_string().contains("not running"),
        "{v}"
    );

    // A stub editor in the request box answers.
    let boxdir = home.runtime.join("vodsmith");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let editor = {
        // Announced before the thread starts, so the first ask below finds
        // the editor even when the thread is slow to be scheduled.
        let mut b = vodsmith_api::editor::EditorBox::open(vodsmith_api::editor::Channel::at(
            boxdir.clone(),
        ));
        let stop = stop.clone();
        std::thread::spawn(move || {
            use vodsmith_api::editor::{Answer, Request};
            let mut seen = Vec::new();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                for f in b.take() {
                    let a = match &f.request {
                        Request::StartRenderQueue => {
                            Answer::refused("the render queue is already rendering")
                        }
                        Request::Open { dir, .. } => {
                            Answer::done(format!("opened {}", dir.display()))
                        }
                    };
                    seen.push(f.request.clone());
                    b.answer(&f.id, &a);
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            seen
        })
    };
    let (err, v) = call(&client, "start_render_queue", json!({})).await;
    assert!(err, "{v}");
    assert_eq!(v["error"]["code"], "refused", "{v}");
    let (err, v) = call(
        &client,
        "open_in_editor",
        json!({ "series": "soh", "number": 3 }),
    )
    .await;
    assert!(!err, "{v}");
    assert!(
        v["data"]["message"].as_str().unwrap().starts_with("opened"),
        "{v}"
    );
    let (err, v) = call(
        &client,
        "open_in_editor",
        json!({ "episode": "/nonexistent" }),
    )
    .await;
    assert!(err, "not a project: {v}");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let seen = editor.join().unwrap();
    assert_eq!(seen.len(), 2, "{seen:?}");
}
