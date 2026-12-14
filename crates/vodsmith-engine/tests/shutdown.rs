//! Dropping an `EngineHandle` never hangs.

use std::time::{Duration, Instant};

use vodsmith_engine::{AudioOutput, Cmd, EngineConfig, SHUTDOWN_TIMEOUT, spawn};

fn engine() -> vodsmith_engine::EngineHandle {
    spawn(EngineConfig {
        resolver: std::sync::Arc::new(|_, _| None),
        audio: AudioOutput::Fake,
        repaint: None,
    })
    .expect("spawn")
}

#[test]
fn drop_of_an_idle_engine_is_prompt() {
    let h = engine();
    let t0 = Instant::now();
    drop(h);
    assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
}

#[test]
fn drop_of_a_wedged_engine_is_bounded() {
    let h = engine();
    h.send(Cmd::DebugBlock(SHUTDOWN_TIMEOUT * 4));
    std::thread::sleep(Duration::from_millis(100));
    let t0 = Instant::now();
    drop(h);
    let took = t0.elapsed();
    assert!(took >= SHUTDOWN_TIMEOUT, "returned early: {took:?}");
    assert!(took < SHUTDOWN_TIMEOUT + Duration::from_secs(2), "{took:?}");
}
