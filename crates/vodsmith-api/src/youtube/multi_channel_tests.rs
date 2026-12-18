//! Uploads to several channels against the fake YouTube: two channels on
//! the shared client and one with its own.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde_json::json;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Project, ProjectSettings};
use vodsmith_core::time::FrameRate;

use super::channels::{self, Channel, Registry};
use super::fake::{Fake, Reply};
use super::oauth::{Token, save_token};
use super::upload::{Uploader, upload_unscheduled};
use super::{Files, now, quota};

const SIZE: usize = 4096;

fn client(id: &str) -> String {
    format!(r#"{{"installed":{{"client_id":"{id}","client_secret":"s"}}}}"#)
}

/// A project in `dir` with a rendered video and its thumbnail, in series
/// `series` (or none) and with its own channel choice.
fn project(dir: &Path, series: Option<&str>, channel: Option<&str>) {
    let out = dir.join("export");
    std::fs::create_dir_all(dir.join(".vodsmith")).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let video = out.join("v.mp4");
    std::fs::write(&video, vec![7u8; SIZE]).unwrap();
    std::fs::write(out.join("v.jpg"), b"jpg").unwrap();
    std::fs::write(
        dir.join(".vodsmith/last-export.json"),
        json!({"request": {"out": video}, "revision": 1, "at": 0}).to_string(),
    )
    .unwrap();
    let mut p = Project::new(ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080));
    p.metadata.title = format!("Video in {}", dir.display());
    p.metadata.series = series.map(Into::into);
    p.metadata.youtube_channel = channel.map(Into::into);
    vodsmith_core::io::save(&p, &ProjectPaths::new(dir)).unwrap();
}

fn sign_in(config: &Path, c: &Channel) {
    let f = channels::files_of(config, c);
    save_token(
        &f.token,
        &Token {
            refresh_token: format!("rt-{}", c.id),
            access_token: format!("at-{}", c.id),
            expires_at: now() + 3600,
            ..Token::default()
        },
    )
    .unwrap();
}

/// Answers the upload calls; records the token of every video insert.
fn server(seen: Arc<Mutex<Vec<String>>>) -> Fake {
    let mut base = String::new();
    Fake::start(move |req| {
        let auth = req.header("authorization").unwrap_or_default().to_string();
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/upload/youtube/v3/videos") => {
                seen.lock().unwrap().push(auth.clone());
                if base.is_empty() {
                    base = format!("http://{}", req.header("host").unwrap());
                }
                let who = auth.trim_start_matches("Bearer at-");
                Reply::json(200, "{}").with(
                    "Location",
                    &format!(
                        "{base}/upload/youtube/v3/videos?uploadType=resumable&upload_id={who}"
                    ),
                )
            }
            ("PUT", "/upload/youtube/v3/videos") => {
                let who = req.query("upload_id").unwrap_or_default();
                assert_eq!(
                    auth,
                    format!("Bearer at-{who}"),
                    "the session's own sign-in"
                );
                Reply::json(200, &format!(r#"{{"id":"vid-{who}"}}"#))
            }
            ("POST", "/upload/youtube/v3/thumbnails/set") => Reply::json(200, "{}"),
            other => panic!("unexpected {other:?}"),
        }
    })
}

#[test]
fn each_project_goes_to_its_channel_and_shared_clients_share_quota() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(Files::in_dir(&config).client, client("shared.apps")).unwrap();
    let main = Channel {
        id: "main".into(),
        title: Some("Main".into()),
        ..Channel::default()
    };
    let second = Channel {
        id: "second".into(),
        ..Channel::default()
    };
    let own = Channel {
        id: "own".into(),
        own_client: true,
        ..Channel::default()
    };
    Registry {
        default: Some("main".into()),
        channels: vec![main.clone(), second.clone(), own.clone()],
    }
    .save(&config)
    .unwrap();
    std::fs::create_dir_all(channels::channel_dir(&config, "own")).unwrap();
    std::fs::write(
        channels::channel_dir(&config, "own").join("client.json"),
        client("other.apps"),
    )
    .unwrap();
    for c in [&main, &second, &own] {
        sign_in(&config, c);
    }

    // A series on the second channel, a video choosing its own channel,
    // and one on the default.
    let series = tmp.path().join("lib/soh");
    std::fs::create_dir_all(&series).unwrap();
    std::fs::write(
        vodsmith_media::series::series_file(&series),
        r#"{"id":"soh","name":"Spirit of Brightvale","youtube_channel":"second"}"#,
    )
    .unwrap();
    let ep = series.join("episodes/ep001");
    project(&ep, Some("soh"), None);
    let solo = tmp.path().join("solo");
    project(&solo, None, Some("own"));
    let plain = tmp.path().join("plain");
    project(&plain, None, None);
    let in_series_on_own = series.join("episodes/ep002");
    project(&in_series_on_own, Some("soh"), Some("own"));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let fake = server(seen.clone());
    let base = channels::resolve(&config, None).unwrap();
    assert_eq!(base.channel.as_deref(), Some("main"));
    let up = |dir: &PathBuf| {
        let files = base.for_project(dir).unwrap();
        let u = Uploader::new(&files, fake.endpoints()).unwrap();
        upload_unscheduled(&u, dir, &AtomicBool::new(false), &mut |_, _| {}).unwrap()
    };
    assert_eq!(up(&ep).video_id, "vid-second");
    assert_eq!(up(&solo).video_id, "vid-own");
    assert_eq!(up(&plain).video_id, "vid-main");
    assert_eq!(
        up(&in_series_on_own).video_id,
        "vid-own",
        "the project's choice wins over its series'"
    );
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "Bearer at-second",
            "Bearer at-own",
            "Bearer at-main",
            "Bearer at-own"
        ]
    );

    // The shared client's ledger counts its two channels once each; the
    // other client has its own.
    let shared = quota::Ledger::load(&Files::in_dir(&config).quota).status(now());
    assert_eq!(shared.inserts, 2);
    let other = channels::files_of(&config, &own).quota;
    assert_ne!(other, Files::in_dir(&config).quota);
    assert_eq!(quota::Ledger::load(&other).status(now()).inserts, 2);

    // Every channel shows in the overview with its client's quota.
    let ov = super::overview(&base);
    let ids: Vec<(&str, bool, u32)> = ov
        .channels
        .iter()
        .map(|c| (c.id.as_str(), c.default, c.quota.inserts))
        .collect();
    assert_eq!(
        ids,
        [("main", true, 2), ("second", false, 2), ("own", false, 2)]
    );

    // A channel that is not on the list is refused, not sent to the default.
    let lost = tmp.path().join("lost");
    project(&lost, None, Some("gone"));
    let e = base.for_project(&lost).unwrap_err().to_string();
    assert!(e.contains("no YouTube channel \"gone\""), "{e}");
}

#[test]
fn signing_in_adds_a_channel_named_after_it_and_again_replaces_its_sign_in() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(Files::in_dir(&config).client, client("shared.apps")).unwrap();
    // The account answering is told by the access token.
    let fake = Fake::start(|req| {
        assert_eq!(req.path, "/youtube/v3/channels");
        let (id, title) = match req.header("authorization").unwrap_or_default() {
            "Bearer at-1" => ("UC1", "Main Channel"),
            "Bearer at-2" => ("UC2", "Second Channel"),
            other => panic!("unexpected sign-in {other}"),
        };
        Reply::json(
            200,
            &format!(r#"{{"items":[{{"id":"{id}","snippet":{{"title":"{title}"}}}}]}}"#),
        )
    });
    let token = |n: u32| Token {
        refresh_token: format!("rt-{n}"),
        access_token: format!("at-{n}"),
        expires_at: now() + 3600,
        ..Token::default()
    };
    let a = channels::add(&config, token(1), None, None, fake.endpoints()).unwrap();
    assert_eq!(a.channel.id, "main-channel");
    assert!(!a.reconnected && a.lookup_error.is_none());
    let b = channels::add(
        &config,
        token(2),
        Some(client("other.apps").as_bytes()),
        Some("second"),
        fake.endpoints(),
    )
    .unwrap();
    assert_eq!(b.channel.id, "second");
    assert!(b.channel.own_client);
    let reg = Registry::load(&config);
    assert!(
        reg.is_default("main-channel"),
        "the first one is the default"
    );
    assert_eq!(reg.channels.len(), 2);
    // The second channel's lookup counted on its own client.
    let own_quota = channels::files_of(&config, &b.channel).quota;
    assert_eq!(quota::Ledger::load(&own_quota).used, 1);
    assert_eq!(quota::Ledger::load(&Files::in_dir(&config).quota).used, 1);

    // Signing in to the first channel again keeps its id and replaces its
    // sign-in.
    let mut again = token(1);
    again.refresh_token = "rt-new".into();
    let c = channels::add(&config, again, None, None, fake.endpoints()).unwrap();
    assert!(c.reconnected);
    assert_eq!(c.channel.id, "main-channel");
    let f = channels::resolve(&config, Some("main-channel")).unwrap();
    let t = super::oauth::load_token(&f.token).unwrap();
    assert_eq!(t.refresh_token, "rt-new");
    assert_eq!(t.channel_title.as_deref(), Some("Main Channel"));
    assert_eq!(Registry::load(&config).channels.len(), 2);
    // No staging folders are left behind.
    let left: Vec<String> = std::fs::read_dir(config.join("youtube/channels"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let mut left = left;
    left.sort();
    assert_eq!(left, ["main-channel", "second"]);
}
