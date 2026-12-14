//! Several engines loading timelines with new URIs at once, then dropped.
//!
//! GES's discoverer manager counts in-flight discoveries per thread (keyed by
//! the thread that started them) but decrements the count on whichever
//! thread dispatches the "discovered" signal. All engine threads use the
//! global default `MainContext`, so without serialising asset loads another
//! engine thread could dispatch a discovery, its counter went negative, and
//! freeing it aborted the process with
//! `ges_discoverer_data_free: assertion failed: (data->n_uri == 0 || !self)`.
//! Adding clips on several threads at once could also fail with
//! "Already in the timeline" (GES names elements from an unlocked global
//! counter). The engine serialises both (see the `vodsmith_engine` crate
//! docs); before that this test aborted on every run.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use vodsmith_core::model::Asset;
use vodsmith_core::time::Ns;
use vodsmith_engine::{
    AudioOutput, Cmd, EngineConfig, Event, MediaResolver, MediaStream, Mode, build, spawn,
};
use vodsmith_media::require_fixtures;

mod common;
use common::*;

/// Resolves to fresh symlinks under `dir`, so every iteration's URIs are new
/// to GES and need a discovery.
fn fresh_resolver(proxy_root: &Path, dir: &Path) -> MediaResolver {
    for key in ["a", "b"] {
        let d = dir.join(key);
        std::fs::create_dir_all(&d).unwrap();
        for f in std::fs::read_dir(proxy_root.join(key)).unwrap() {
            let f = f.unwrap();
            std::os::unix::fs::symlink(f.path(), d.join(f.file_name())).unwrap();
        }
    }
    let dir = dir.to_path_buf();
    Arc::new(move |asset: &Asset, stream| {
        let d = dir.join(&asset.cache_key);
        let file = match stream {
            MediaStream::Video => vodsmith_core::io::find_video_proxy(&d).expect("video proxy"),
            MediaStream::Audio(n) => d.join(format!("audio_{n}.wav")),
        };
        ges::glib::filename_to_uri(file, None)
            .ok()
            .map(|u| u.to_string())
    })
}

#[test]
fn concurrent_loads_of_new_uris_then_drop_do_not_abort() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let proxy_root = proxies(&fixtures);
    let iterations: usize = std::env::var("VODSMITH_DISCOVERY_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let tmp = tempfile::tempdir().unwrap();
    for i in 0..iterations {
        let project = Arc::new(two_clips_project());
        // Three sets of new URIs; four engines and this thread load them at
        // once (some share a set, so one waits on another's discovery). The
        // first engine is dropped right after its load command, the others
        // once loaded.
        let resolvers: Vec<_> = (0..3)
            .map(|k| fresh_resolver(&proxy_root, &tmp.path().join(format!("{i}-{k}"))))
            .collect();
        let engines: Vec<_> = (0..4)
            .map(|n| {
                let h = spawn(EngineConfig {
                    resolver: resolvers[n % 3].clone(),
                    audio: AudioOutput::Fake,
                    repaint: None,
                })
                .expect("spawn");
                h.send(Cmd::Load {
                    project: project.clone(),
                    position: Ns::ZERO,
                });
                h
            })
            .collect();
        let gt = build(&project, resolvers[1].clone(), Mode::Render).expect("build");
        drop(gt);
        for (n, h) in engines.into_iter().enumerate() {
            if n > 0 {
                loop {
                    match h.events().recv_timeout(Duration::from_secs(30)) {
                        Ok(Event::Loaded) => break,
                        Ok(Event::Error(e)) => panic!("engine error: {e}"),
                        Ok(_) => {}
                        Err(_) => panic!("timed out waiting for Loaded"),
                    }
                }
            }
            drop(h);
        }
    }
    // Let GES's 1 s discoverer cleanup timeouts run (that is where a
    // miscounted discoverer used to be freed and abort).
    let h = spawn(EngineConfig {
        resolver: Arc::new(|_, _| None),
        audio: AudioOutput::Fake,
        repaint: None,
    })
    .expect("spawn");
    std::thread::sleep(Duration::from_millis(1500));
    drop(h);
}
