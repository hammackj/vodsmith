//! The agent pill opens "Connect an agent", the dialog shows the
//! commands for this binary and the agent's status, and the editor tells
//! `vodsmith mcp` which episode is open (the live file).

use egui_kittest::kittest::Queryable;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Marker, MarkerId, MarkerKind};
use vodsmith_core::time::Ns;

use super::Editor;
use crate::ui::agent::{claude_code_command, claude_desktop_json};

#[test]
fn pill_opens_the_dialog_with_this_binarys_commands() {
    let mut ed = Editor::new();
    assert!(!ed.app().connect_dialog_open());
    ed.click("Agent: not connected");
    assert!(ed.app().connect_dialog_open());
    // This binary (not an AppImage in the tests).
    let exe = crate::ui::agent::command_path().unwrap();
    assert!(exe.is_absolute());
    ed.wait_for_label("Connect an agent");
    assert!(
        ed.has_label(&claude_code_command(&exe)),
        "the Claude Code command"
    );
    assert!(ed.has_label(&claude_desktop_json(&exe)), "the JSON snippet");
    assert!(ed.has_label("Copy command") && ed.has_label("Copy JSON"));
    assert!(ed.has_label("No agent is connected"));
    assert!(ed.has_label("No agent changes yet"));
}

#[test]
fn the_commands_name_the_binary_and_no_episode() {
    let exe = std::path::Path::new("/opt/cut line/vodsmith");
    assert_eq!(
        claude_code_command(exe),
        "claude mcp add vodsmith -- '/opt/cut line/vodsmith' mcp"
    );
    assert_eq!(
        claude_code_command("/usr/bin/vodsmith".as_ref()),
        "claude mcp add vodsmith -- /usr/bin/vodsmith mcp"
    );
    let json: serde_json::Value =
        serde_json::from_str(&claude_desktop_json("/usr/bin/vodsmith".as_ref())).unwrap();
    assert_eq!(
        json["mcpServers"]["vodsmith"],
        serde_json::json!({ "command": "/usr/bin/vodsmith", "args": ["mcp"] })
    );
}

#[test]
fn status_shows_the_agent_its_last_action_and_undoes_it() {
    let mut ed = Editor::new();
    ed.click("Agent: not connected");
    let shared = ed.app().shared().unwrap();
    shared.note_agent_request();
    shared
        .execute_as_agent(
            EditCommand::ReplaceMarkers {
                remove: vec![],
                insert: vec![Marker {
                    id: MarkerId(900),
                    at: Ns::ZERO,
                    name: "agent mark".into(),
                    kind: MarkerKind::Note,
                }],
            },
            None,
        )
        .expect("agent edit");
    ed.settle("the UI sees the agent's edit", |a| {
        a.project().is_some_and(|p| !p.markers.is_empty())
    });
    ed.wait_for_label("An agent is working");
    assert!(
        ed.h.query_by_label_contains("Last agent action:").is_some(),
        "the last action"
    );
    ed.click("Undo last agent change");
    ed.settle("the UI sees the undo", |a| {
        a.project().is_some_and(|p| p.markers.is_empty())
    });
}

#[test]
fn the_live_file_follows_the_open_episode() {
    let tmp = tempfile::tempdir().unwrap();
    let live = tmp.path().join("runtime").join("live.json");
    let mut ed = Editor::new();
    assert!(!live.exists());
    ed.app_mut().use_live_file_for_test(live.clone());
    let info = vodsmith_api::live::read_live(&live).expect("live file for the open episode");
    assert_eq!(info.pid, std::process::id());
    assert_eq!(
        info.episode_dir.canonicalize().unwrap(),
        ed.project_dir().canonicalize().unwrap()
    );
    assert!(info.token_path.ends_with(".vodsmith/api-token"));
    assert!(info.port > 0);
    ed.app_mut().close_project_for_test();
    assert!(!live.exists(), "removed when the episode closes");
}
