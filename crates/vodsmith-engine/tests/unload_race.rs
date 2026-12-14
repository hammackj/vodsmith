//! Unloading a player while its compositions are still initialising
//! must not crash.
//!
//! `nlecomposition`'s `_stop_task` clears `comp->task` before joining the
//! task thread, while that thread may be inside `_assert_proper_thread`
//! reading `comp->task->thread` (GES 1.28.8, nlecomposition.c:372). Before the
//! fix, closing a player right after opening it segfaulted on the
//! composition's task thread. These tests open players and tear them down
//! again at varied delays around the preroll.
//!
//! The race window is a few instructions, so plain timing almost never hits
//! it (0 crashes in 20,000 iterations before the fix). The widened test
//! makes it reproducible: this binary interposes `gst_task_get_state` (see
//! [`gst_task_get_state`] and `build.rs`) and sleeps inside it when a
//! composition's own task thread calls it, which is exactly the middle of
//! the racy check. Before the fix that crashed within the first iterations.
//!
//! `VODSMITH_UNLOAD_STRESS_ITERS` (default 200) sets the iteration count, for
//! longer soak runs.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use vodsmith_core::time::Ns;
use vodsmith_engine::{
    AudioOutput, Cmd, EngineConfig, Event, SHUTDOWN_TIMEOUT, proxy_resolver, spawn,
};
use vodsmith_media::require_fixtures;

mod common;
use common::*;

/// Sleep (µs) inside `gst_task_get_state` on a composition's task thread;
/// 0 = no widening.
static WIDEN_US: AtomicU64 = AtomicU64::new(0);

/// Test-only interposer for GStreamer's `gst_task_get_state` (exported from
/// this executable by `build.rs`, so `libgstnle` calls this one). Forwards
/// to the real function, then, while [`WIDEN_US`] is set and the caller is a
/// composition's own task thread, sleeps. `nlecomposition`'s
/// `_assert_proper_thread` calls it between checking `comp->task` and
/// reading `comp->task->thread`, so the sleep widens the race
/// from a few instructions to milliseconds.
///
/// # Safety
/// Called by GStreamer with a valid `GstTask` (or NULL), like the real one.
#[allow(unsafe_code)] // test-only symbol interposition, see the doc comment
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gst_task_get_state(
    task: *mut gst::ffi::GstTask,
) -> gst::ffi::GstTaskState {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::OnceLock;
    type GetState = unsafe extern "C" fn(*mut gst::ffi::GstTask) -> gst::ffi::GstTaskState;
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    // glibc's RTLD_NEXT: the next definition after this executable, i.e.
    // libgstreamer's.
    const RTLD_NEXT: *mut c_void = -1isize as *mut c_void;
    static REAL: OnceLock<usize> = OnceLock::new();
    // SAFETY: dlsym with a NUL-terminated name; the result is checked for
    // NULL and has the real function's signature.
    let real =
        *REAL.get_or_init(|| unsafe { dlsym(RTLD_NEXT, c"gst_task_get_state".as_ptr()) } as usize);
    assert!(real != 0, "real gst_task_get_state not found");
    // SAFETY: `real` is libgstreamer's `gst_task_get_state` (non-NULL above).
    let state = unsafe { std::mem::transmute::<usize, GetState>(real)(task) };
    let us = WIDEN_US.load(Ordering::Relaxed);
    if us > 0 && !task.is_null() {
        // SAFETY: `task` is a live GstTask (GStreamer holds it while calling
        // us); `thread` and the object name are plain reads of its fields.
        let (own_thread, name) = unsafe {
            (
                (*task).thread == gst::glib::ffi::g_thread_self(),
                (*task).object.name,
            )
        };
        // SAFETY: a GstObject name is NULL or a NUL-terminated string.
        let is_comp = !name.is_null()
            && unsafe { CStr::from_ptr(name) }
                .to_bytes()
                .windows(14)
                .any(|w| w == b"nlecomposition");
        if own_thread && is_comp {
            std::thread::sleep(Duration::from_micros(us));
        }
    }
    state
}

fn iterations() -> u64 {
    std::env::var("VODSMITH_UNLOAD_STRESS_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200)
}

/// Delay before tearing down: mostly inside the first ~40 ms (timeline
/// build, READY->PAUSED, stack initialisation), some later (preroll done).
fn delay(rng: &mut Rng) -> Duration {
    match rng.below(10) {
        0 => Duration::ZERO,
        1..=7 => Duration::from_micros(rng.below(40_000)),
        _ => Duration::from_micros(40_000 + rng.below(160_000)),
    }
}

/// Loads, waits a varied delay, then loads again: each `Load` unloads the
/// previous pipeline, the same `State::unload` a shutdown runs. Every 10th
/// iteration drops the whole engine instead (the `Shutdown` path).
#[test]
fn unload_while_initialising_does_not_crash() {
    let fixtures = require_fixtures!();
    let _g = serial();
    WIDEN_US.store(0, Ordering::Relaxed);
    stress(&fixtures, iterations());
}

/// The same with the race window widened to 2 ms (see [`gst_task_get_state`]).
/// Fewer iterations: each composition update now takes milliseconds.
#[test]
fn unload_during_a_widened_stack_update_does_not_crash() {
    let fixtures = require_fixtures!();
    let _g = serial();
    WIDEN_US.store(2_000, Ordering::Relaxed);
    let _reset = Reset;
    stress(&fixtures, iterations() / 4);
}

/// Turns the widening off again, also when the test panics.
struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        WIDEN_US.store(0, Ordering::Relaxed);
    }
}

fn stress(fixtures: &std::path::Path, iters: u64) {
    let watchdog = Watchdog::new();
    let resolver = proxy_resolver(proxies(fixtures));
    let project = Arc::new(two_clips_project());
    let mut rng = Rng(0x5eed_0005);
    let new_engine = || {
        spawn(EngineConfig {
            resolver: resolver.clone(),
            audio: AudioOutput::Fake,
            repaint: None,
        })
        .expect("spawn")
    };
    let mut h = new_engine();
    let mut slowest_drop = Duration::ZERO;
    for i in 0..iters {
        watchdog.pet();
        h.send(Cmd::Load {
            project: project.clone(),
            position: Ns::ZERO,
        });
        std::thread::sleep(delay(&mut rng));
        if i % 10 == 9 {
            let t0 = Instant::now();
            drop(std::mem::replace(&mut h, new_engine()));
            slowest_drop = slowest_drop.max(t0.elapsed());
        }
        while let Some(e) = h.try_event() {
            if let Event::Error(e) = e {
                panic!("iteration {i}: engine error: {e}");
            }
        }
    }
    // The last engine still works after all that.
    h.send(Cmd::Load {
        project: project.clone(),
        position: Ns::ZERO,
    });
    let t0 = Instant::now();
    loop {
        watchdog.pet();
        let left = Duration::from_secs(30).saturating_sub(t0.elapsed());
        match h.events().recv_timeout(left) {
            Ok(Event::Loaded) => break,
            Ok(Event::Error(e)) => panic!("final load: {e}"),
            Ok(_) => {}
            Err(_) => panic!("final load timed out"),
        }
    }
    let t0 = Instant::now();
    drop(h);
    slowest_drop = slowest_drop.max(t0.elapsed());
    // Every drop joined the thread (none was detached as wedged).
    assert!(
        slowest_drop < SHUTDOWN_TIMEOUT,
        "a drop took {slowest_drop:?}"
    );
    eprintln!("{iters} iterations, slowest drop {slowest_drop:?}");
}
