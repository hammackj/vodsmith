//! The Nox sync against a small in-memory Nox (the routes VODsmith
//! uses), over plain HTTP on 127.0.0.1. Only with the `nox` feature.
#![cfg(feature = "nox")]

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path as UrlPath, Query, State};
use axum::routing::{get, patch, post, put};
use axum::{Json, http::StatusCode};
use serde_json::{Value, json};
use vodsmith_api::nox::client::Client;
use vodsmith_api::nox::rules::Stage;
use vodsmith_api::nox::sync::{self, Event};
use vodsmith_core::model::{Project, ProjectSettings};
use vodsmith_core::time::FrameRate;

#[derive(Clone, Default)]
struct Card {
    id: String,
    number: i64,
    title: String,
    column: String,
    description: String,
    due: String,
    labels: Vec<String>,
    cover: Option<String>,
    attachments: Vec<(String, String)>,
    comments: Vec<String>,
    /// The cards depending on this one: id, title.
    depended_on_by: Vec<(String, String)>,
}

#[derive(Default)]
struct Board {
    cards: Vec<Card>,
    next: i64,
    tickets: HashMap<String, (String, String)>,
    issued: usize,
    /// Every write, as `METHOD path`.
    writes: Vec<String>,
}

type Shared = Arc<Mutex<Board>>;

const COLUMNS: [(&str, &str); 5] = [
    ("c0", "Backlog"),
    ("c1", "Ready To Edit"),
    ("c2", "Editing"),
    ("c3", "Processing"),
    ("c4", "Scheduled"),
];

fn title_of(col: &str) -> String {
    COLUMNS
        .iter()
        .find(|(id, _)| *id == col)
        .map_or(String::new(), |(_, t)| t.to_string())
}

fn id_of(title: &str) -> String {
    COLUMNS
        .iter()
        .find(|(_, t)| *t == title)
        .map_or(String::new(), |(id, _)| id.to_string())
}

fn view(c: &Card) -> Value {
    json!({
        "id": c.id, "number": c.number, "ref": format!("YT-{}", c.number),
        "title": c.title, "columnId": id_of(&c.column), "columnTitle": c.column,
        "description": c.description, "dueDate": c.due,
        "labels": c.labels.iter().map(|l| json!({ "id": l, "name": l })).collect::<Vec<_>>(),
        "attachments": c.attachments.iter().map(|(id, n)| json!({ "id": id, "name": n })).collect::<Vec<_>>(),
        "dependedOnBy": c.depended_on_by.iter().map(|(id, t)| json!({ "id": id, "title": t })).collect::<Vec<_>>(),
    })
}

fn find<'a>(b: &'a mut Board, id: &str) -> Option<&'a mut Card> {
    b.cards
        .iter_mut()
        .find(|c| c.id == id || format!("YT-{}", c.number) == id)
}

fn app(state: Shared) -> Router {
    Router::new()
        .route(
            "/boards",
            get(|| async { Json(json!([{ "id": "b1", "name": "YouTube", "prefix": "YT" }])) }),
        )
        .route(
            "/boards/b1/columns",
            get(|| async {
                Json(json!(COLUMNS
                    .iter()
                    .map(|(id, t)| json!({ "id": id, "title": t }))
                    .collect::<Vec<_>>()))
            }),
        )
        .route(
            "/boards/b1/cards/search",
            get(
                |State(s): State<Shared>, Query(q): Query<HashMap<String, String>>| async move {
                    let words: Vec<String> = q
                        .get("q")
                        .map(|x| x.to_lowercase())
                        .unwrap_or_default()
                        .split_whitespace()
                        .map(String::from)
                        .collect();
                    let b = s.lock().unwrap();
                    let cards: Vec<Value> = b
                        .cards
                        .iter()
                        .filter(|c| words.iter().all(|w| c.title.to_lowercase().contains(w)))
                        .map(view)
                        .collect();
                    Json(json!({ "total": cards.len(), "cards": cards }))
                },
            ),
        )
        .route(
            "/boards/b1/columns/{col}/cards",
            post(
                |State(s): State<Shared>, UrlPath(col): UrlPath<String>, Json(body): Json<Value>| async move {
                    let mut b = s.lock().unwrap();
                    b.next += 1;
                    let n = b.next;
                    let card = Card {
                        id: format!("id{n}"),
                        number: n,
                        title: body["title"].as_str().unwrap_or_default().into(),
                        column: title_of(&col),
                        due: body["dueDate"].as_str().unwrap_or_default().into(),
                        labels: body["labels"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|l| l.as_str().map(String::from)).collect())
                            .unwrap_or_default(),
                        ..Card::default()
                    };
                    b.writes.push(format!("POST create {}", card.title));
                    let v = view(&card);
                    b.cards.push(card);
                    (StatusCode::CREATED, Json(v))
                },
            ),
        )
        .route(
            "/cards/{id}",
            get(|State(s): State<Shared>, UrlPath(id): UrlPath<String>| async move {
                let mut b = s.lock().unwrap();
                match find(&mut b, &id) {
                    Some(c) => (StatusCode::OK, Json(view(c))),
                    None => (StatusCode::NOT_FOUND, Json(json!({ "error": "no card" }))),
                }
            })
            .patch(
                |State(s): State<Shared>, UrlPath(id): UrlPath<String>, Json(body): Json<Value>| async move {
                    let mut b = s.lock().unwrap();
                    b.writes.push(format!("PATCH {}", body));
                    let c = find(&mut b, &id).unwrap();
                    if let Some(t) = body["title"].as_str() {
                        c.title = t.into();
                    }
                    if let Some(t) = body["description"].as_str() {
                        c.description = t.into();
                    }
                    if let Some(t) = body["dueDate"].as_str() {
                        c.due = t.into();
                    }
                    for l in body["removeLabels"].as_array().into_iter().flatten() {
                        c.labels.retain(|x| Some(x.as_str()) != l.as_str());
                    }
                    for l in body["addLabels"].as_array().into_iter().flatten() {
                        let l = l.as_str().unwrap().to_string();
                        if !c.labels.contains(&l) {
                            c.labels.push(l);
                        }
                    }
                    if let Some(a) = body["cover"]["attachmentId"].as_str() {
                        c.cover = Some(a.into());
                    }
                    Json(view(c))
                },
            ),
        )
        .route(
            "/cards/{id}/move",
            post(
                |State(s): State<Shared>, UrlPath(id): UrlPath<String>, Json(body): Json<Value>| async move {
                    let mut b = s.lock().unwrap();
                    let col = title_of(body["toColumnId"].as_str().unwrap());
                    b.writes.push(format!("MOVE {col}"));
                    let c = find(&mut b, &id).unwrap();
                    c.column = col;
                    Json(view(c))
                },
            ),
        )
        .route(
            "/cards/{id}/upload-tickets",
            post(
                |State(s): State<Shared>, UrlPath(id): UrlPath<String>, Json(body): Json<Value>| async move {
                    let mut b = s.lock().unwrap();
                    b.issued += 1;
                    let tok = format!("t{}", b.issued);
                    let name = body["filename"].as_str().unwrap().to_string();
                    b.tickets.insert(tok.clone(), (id, name));
                    (StatusCode::CREATED, Json(json!({ "path": format!("/upload-ticket/{tok}") })))
                },
            ),
        )
        .route(
            "/upload-ticket/{tok}",
            put(|State(s): State<Shared>, UrlPath(tok): UrlPath<String>| async move {
                let mut b = s.lock().unwrap();
                let (card, name) = b.tickets.remove(&tok).unwrap();
                let att = format!("a-{tok}");
                b.writes.push(format!("UPLOAD {name}"));
                find(&mut b, &card).unwrap().attachments.push((att.clone(), name));
                (StatusCode::CREATED, Json(json!({ "id": att })))
            }),
        )
        .route(
            "/cards/{id}/attachments/{att}",
            axum::routing::delete(
                |State(s): State<Shared>, UrlPath((id, att)): UrlPath<(String, String)>| async move {
                    let mut b = s.lock().unwrap();
                    b.writes.push(format!("DELETE {att}"));
                    find(&mut b, &id).unwrap().attachments.retain(|(a, _)| *a != att);
                    Json(json!({}))
                },
            ),
        )
        .route(
            "/cards/{id}/comments",
            post(
                |State(s): State<Shared>, UrlPath(id): UrlPath<String>, Json(body): Json<Value>| async move {
                    let mut b = s.lock().unwrap();
                    b.writes.push("COMMENT".into());
                    let text = body["text"].as_str().unwrap().to_string();
                    find(&mut b, &id).unwrap().comments.push(text);
                    (StatusCode::CREATED, Json(json!({ "id": "m1" })))
                },
            ),
        )
        .route("/never", patch(|| async { "" }))
        .with_state(state)
}

/// The mock on a free port, and its state.
fn serve(board: Board) -> (String, Shared, std::thread::JoinHandle<()>) {
    let state: Shared = Arc::new(Mutex::new(board));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let s = state.clone();
    let h = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let l = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(l, app(s)).await.unwrap();
        });
    });
    (url, state, h)
}

fn episode(dir: &Path, ep: u32, subtitle: Option<&str>) -> Project {
    let (mut p, paths) =
        vodsmith_core::io::create(dir, ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080))
            .unwrap();
    p.metadata.series = Some("testchar".into());
    p.metadata.episode = Some(ep);
    p.metadata.subtitle = subtitle.map(String::from);
    p.metadata.title = match subtitle {
        Some(s) => format!("{s} - Testchar's Journey - {ep}"),
        None => format!("Testchar's Journey - {ep}"),
    };
    vodsmith_core::io::save(&p, &paths).unwrap();
    p
}

#[test]
fn a_video_links_its_card_and_keeps_it_up_to_date() {
    let board = Board {
        cards: vec![Card {
            id: "id7".into(),
            number: 1184,
            title: "XXX - Testchar's Journey - 7".into(),
            column: "Ready To Edit".into(),
            description: "Way of Combat\n- quest link".into(),
            due: "2026-10-29".into(),
            labels: vec!["Ready To Edit".into()],
            ..Card::default()
        }],
        next: 1200,
        ..Board::default()
    };
    let (url, state, _h) = serve(board);
    let client = Client::connect(&url, "nox_st_test", "YouTube", None).unwrap();
    assert_eq!(client.board(), "b1");
    let t = tempfile::tempdir().unwrap();

    // Episode 7 finds its card and takes its release date; the placeholder
    // title stays while there is no subtitle.
    let dir7 = t.path().join("testchar/episodes/ep007");
    let mut p7 = episode(&dir7, 7, None);
    let r = sync::sync_project(
        &client,
        &dir7,
        &p7,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Refresh,
    )
    .unwrap();
    assert_eq!(r.reference.as_deref(), Some("YT-1184"));
    assert_eq!(r.release_from_card.as_deref(), Some("2026-10-29"));
    assert_eq!(sync::load_state(&dir7).reference, "YT-1184");
    {
        let b = state.lock().unwrap();
        assert_eq!(b.cards[0].title, "XXX - Testchar's Journey - 7");
        assert!(b.writes.is_empty(), "nothing to write yet: {:?}", b.writes);
    }

    // Named, described, summarised, dated, edited and with a thumbnail.
    p7.metadata.subtitle = Some("The Hole".into());
    p7.metadata.title = "The Hole - Testchar's Journey - 7".into();
    p7.metadata.summary = Some("We dig.".into());
    p7.metadata.description = "Into the hole.".into();
    p7.metadata.release_date = Some("2026-11-01 18:00".into());
    std::fs::create_dir_all(dir7.join("thumbnails")).unwrap();
    std::fs::write(dir7.join("thumbnails/test_ep07.jpg"), b"jpg").unwrap();
    std::fs::write(dir7.join("thumbnails/test_ep07.png"), b"png").unwrap();
    let r = sync::sync_project(
        &client,
        &dir7,
        &p7,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Stage(Stage::Editing),
    )
    .unwrap();
    assert!(r.done.contains(&"moved to Editing".to_string()), "{r:?}");
    {
        let b = state.lock().unwrap();
        let c = &b.cards[0];
        assert_eq!(c.title, "The Hole - Testchar's Journey - 7");
        assert!(
            c.description.starts_with("Way of Combat\n- quest link"),
            "{}",
            c.description
        );
        assert!(c.description.contains("We dig.") && c.description.contains("Into the hole."));
        assert_eq!(c.due, "2026-11-01T18:00");
        assert_eq!(c.column, "Editing");
        assert_eq!(c.labels, ["Editing"]);
        assert_eq!(c.attachments.len(), 1);
        assert_eq!(
            c.attachments[0].1, "test_ep07.png",
            "the PNG goes up when there is one"
        );
        assert_eq!(c.cover.as_deref(), Some(c.attachments[0].0.as_str()));
    }

    // Again: nothing changed, nothing written; a stage behind is no move.
    state.lock().unwrap().writes.clear();
    sync::sync_project(
        &client,
        &dir7,
        &p7,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Stage(Stage::ReadyToEdit),
    )
    .unwrap();
    assert!(state.lock().unwrap().writes.is_empty());

    // The date moved on the board comes into the project, not written over.
    state.lock().unwrap().cards[0].due = "2026-11-27".into();
    let r = sync::sync_project(
        &client,
        &dir7,
        &p7,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Refresh,
    )
    .unwrap();
    assert_eq!(r.release_from_card.as_deref(), Some("2026-11-27"));
    assert!(
        state.lock().unwrap().writes.is_empty(),
        "the card keeps its date"
    );
    // Then the project moves it: the card follows.
    p7.metadata.release_date = Some("2026-11-28".into());
    sync::sync_project(
        &client,
        &dir7,
        &p7,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Refresh,
    )
    .unwrap();
    assert_eq!(state.lock().unwrap().cards[0].due, "2026-11-28");
    p7.metadata.release_date = Some("2026-11-01 18:00".into());
    sync::sync_project(
        &client,
        &dir7,
        &p7,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Refresh,
    )
    .unwrap();
    state.lock().unwrap().writes.clear();

    // A new thumbnail replaces the cover (the old attachment goes); an
    // export comments and moves on.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(dir7.join("thumbnails/test_ep07.png"), b"png2").unwrap();
    sync::sync_project(
        &client,
        &dir7,
        &p7,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Stage(Stage::Processing),
    )
    .unwrap();
    sync::sync_project(
        &client,
        &dir7,
        &p7,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Exported("Exported test_ep07.mp4".into()),
    )
    .unwrap();
    {
        let b = state.lock().unwrap();
        let c = &b.cards[0];
        assert_eq!(c.attachments.len(), 1, "the old cover was deleted");
        assert_eq!(c.column, "Processing");
        assert_eq!(c.comments, ["Exported test_ep07.mp4"]);
    }

    // Episode 8 has no card: one is made in Ready To Edit, titled the way
    // the owner does.
    let dir8 = t.path().join("testchar/episodes/ep008");
    let p8 = episode(&dir8, 8, None);
    let r = sync::sync_project(
        &client,
        &dir8,
        &p8,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Stage(Stage::ReadyToEdit),
    )
    .unwrap();
    assert_eq!(r.reference.as_deref(), Some("YT-1201"));
    let b = state.lock().unwrap();
    let c = b.cards.iter().find(|c| c.number == 1201).unwrap();
    assert_eq!(c.title, "XXX - Testchar's Journey - 8");
    assert_eq!(c.column, "Ready To Edit");
    assert_eq!(c.labels, ["Ready To Edit"]);
}

#[test]
fn the_board_names_come_from_the_settings() {
    let (url, state, _h) = serve(Board {
        next: 10,
        ..Board::default()
    });
    let names = vodsmith_api::nox::settings::Names {
        ready_column: "Backlog".into(),
        new_card_title: "TBD: {series} #{episode}".into(),
        ..Default::default()
    };
    let client = Client::connect(&url, "nox_st_test", "YouTube", None)
        .unwrap()
        .with_names(names);
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("testchar/episodes/ep003");
    let p = episode(&dir, 3, None);
    sync::sync_project(
        &client,
        &dir,
        &p,
        Some("Testchar's Journey"),
        Some(t.path()),
        &Event::Stage(Stage::ReadyToEdit),
    )
    .unwrap();
    let b = state.lock().unwrap();
    assert_eq!(b.cards[0].title, "TBD: Testchar's Journey #3");
    assert_eq!(b.cards[0].column, "Backlog");
    assert_eq!(b.cards[0].labels, ["Backlog"]);
}

#[test]
fn a_card_in_scheduled_is_never_moved_back() {
    let board = Board {
        cards: vec![Card {
            id: "id4".into(),
            number: 1084,
            title: "The Start - Testchar's Journey - 4".into(),
            column: "Scheduled".into(),
            ..Card::default()
        }],
        ..Board::default()
    };
    let (url, state, _h) = serve(board);
    let client = Client::connect(&url, "t", "b1", None).unwrap();
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("ep004");
    let p = episode(&dir, 4, Some("The Start"));
    sync::sync_project(
        &client,
        &dir,
        &p,
        Some("Testchar's Journey"),
        None,
        &Event::Stage(Stage::Processing),
    )
    .unwrap();
    assert_eq!(state.lock().unwrap().cards[0].column, "Scheduled");
}

#[test]
fn a_due_date_first_set_on_a_linked_card_comes_into_the_project() {
    let board = Board {
        cards: vec![Card {
            id: "id9".into(),
            number: 1090,
            title: "XXX - Testchar's Journey - 9".into(),
            column: "Ready To Edit".into(),
            ..Card::default()
        }],
        ..Board::default()
    };
    let (url, state, _h) = serve(board);
    let client = Client::connect(&url, "t", "b1", None).unwrap();
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("ep009");
    let p = episode(&dir, 9, None);
    let sync = |client: &Client| {
        sync::sync_project(
            client,
            &dir,
            &p,
            Some("Testchar's Journey"),
            None,
            &Event::Refresh,
        )
        .unwrap()
    };
    // Linked while neither side has a date.
    let r = sync(&client);
    assert_eq!(r.reference.as_deref(), Some("YT-1090"));
    assert_eq!(r.release_from_card, None);

    // The owner then gives the card a date on the board.
    state.lock().unwrap().cards[0].due = "2027-01-05T10:00".into();
    let r = sync(&client);
    assert_eq!(r.release_from_card.as_deref(), Some("2027-01-05 10:00"));
    assert_eq!(
        state.lock().unwrap().cards[0].due,
        "2027-01-05T10:00",
        "the card keeps its date"
    );
}

#[test]
fn a_short_links_the_card_of_its_range_and_takes_its_title() {
    use vodsmith_core::model::{Author, Short, ShortId};
    use vodsmith_core::time::{Ns, Range};
    use vodsmith_media::videos::{ShortSource, VideoList};

    let short_card = |id: &str, n: i64, title: &str, from: &str| Card {
        id: id.into(),
        number: n,
        title: title.into(),
        column: "Scheduled".into(),
        description: format!("Short from NJ 4 (YT-1213), {from}: something happens."),
        due: "2026-11-07".into(),
        ..Card::default()
    };
    let board = Board {
        cards: vec![
            Card {
                id: "ep4".into(),
                number: 1213,
                title: "Testchar Runs Away - Testchar's Journey - 4".into(),
                column: "Scheduled".into(),
                depended_on_by: vec![
                    ("s1".into(), "Big Pull - Testchar's Journey #Shorts".into()),
                    (
                        "s2".into(),
                        "Running Away - Testchar's Journey #Shorts".into(),
                    ),
                ],
                ..Card::default()
            },
            short_card(
                "s1",
                1245,
                "Big Pull - Testchar's Journey #Shorts",
                "4:10\u{2013}4:40",
            ),
            short_card(
                "s2",
                1246,
                "Running Away - Testchar's Journey #Shorts",
                "19:32\u{2013}20:06",
            ),
        ],
        next: 1300,
        ..Board::default()
    };
    let (url, state, _h) = serve(board);
    let client = Client::connect(&url, "tok", "YouTube", None).unwrap();
    let lib = tempfile::tempdir().unwrap();

    // The episode, linked to its card, with a short at 19:32.
    let ep_dir = lib.path().join("testchar/episodes/ep004");
    let mut ep = episode(&ep_dir, 4, Some("Testchar Runs Away"));
    ep.shorts.push(Short {
        id: ShortId(50),
        name: "run".into(),
        range: Range::new(Ns::from_secs_f64(1172.0), Ns::from_secs_f64(1206.0)),
        crop: Vec::new(),
        captions: None,
        hide_titles: false,
        created_by: Author::User,
    });
    // A timeline long enough for it (projects are checked when they load).
    let mut game = vodsmith_core::testutil::project_with_assets().assets[0].clone();
    game.duration = Ns::from_secs_f64(1500.0);
    let v1 = ep
        .tracks
        .iter()
        .find(|t| t.kind == vodsmith_core::model::TrackKind::Video)
        .unwrap()
        .id;
    let clip = vodsmith_core::model::Clip {
        track: v1,
        asset: game.id,
        ..vodsmith_core::testutil::clip(60, v1, Ns(0), Ns::from_secs_f64(1300.0))
    };
    ep.assets.push(game);
    ep.clips.push(clip);
    ep.next_id = ep.next_id.max(61);
    vodsmith_core::io::save(&ep, &vodsmith_core::io::ProjectPaths::new(&ep_dir)).unwrap();
    sync::save_state(
        &ep_dir,
        &sync::NoxState {
            card_id: "ep4".into(),
            reference: "YT-1213".into(),
            ..sync::NoxState::default()
        },
    )
    .unwrap();

    // Its short's video, still titled as made.
    let mut list = VideoList::load_from(lib.path()).unwrap();
    let (_, dir) = list
        .add_short(
            "Highlight 0-19-32.000",
            ShortSource {
                series: Some("testchar".into()),
                episode: Some(4),
                project: ep_dir.clone(),
                short: ShortId(50),
                number: None,
            },
        )
        .unwrap();
    let (mut p, paths) = vodsmith_core::io::create(
        &dir,
        ProjectSettings::new(FrameRate::new(60, 1), 1080, 1920),
    )
    .unwrap();
    p.metadata.title = "Highlight 0-19-32.000".into();
    vodsmith_core::io::save(&p, &paths).unwrap();

    let r = sync::sync_project(&client, &dir, &p, None, Some(lib.path()), &Event::Refresh).unwrap();
    assert_eq!(r.reference.as_deref(), Some("YT-1246"));
    assert_eq!(
        r.title_from_card.as_deref(),
        Some("Running Away - Testchar's Journey #Shorts")
    );
    assert_eq!(r.release_from_card.as_deref(), Some("2026-11-07"));
    {
        let b = state.lock().unwrap();
        let card = b.cards.iter().find(|c| c.id == "s2").unwrap();
        assert_eq!(
            card.title, "Running Away - Testchar's Journey #Shorts",
            "the placeholder title is not written to the card"
        );
    }

    // Once linked to YouTube, the card's section gives the video.
    std::fs::write(
        dir.join(".vodsmith/youtube.json"),
        r#"{"video_id":"vid0000000s","privacy":"private","linked_at":1}"#,
    )
    .unwrap();
    sync::sync_project(&client, &dir, &p, None, Some(lib.path()), &Event::Refresh).unwrap();
    let b = state.lock().unwrap();
    let card = b.cards.iter().find(|c| c.id == "s2").unwrap();
    assert!(
        card.description.starts_with("Short from NJ 4"),
        "{}",
        card.description
    );
    assert!(
        card.description
            .contains("**YouTube** https://youtu.be/vid0000000s (private)"),
        "{}",
        card.description
    );
}
