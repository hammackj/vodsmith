//! Preview measurement harness, not a regression test: skips unless
//! `VODSMITH_BENCH_PROJECT` names a project directory (read only, e.g. one with
//! a real OBS recording). `VODSMITH_BENCH_PROXIES` is the proxies dir to
//! resolve against (point it at a dir with only the audio WAVs to measure
//! the original, or at the project's own to measure the proxy). With
//! `RUST_LOG=vodsmith_engine=info` it logs the decoders the pipeline picked
//! (`nvh264dec` for the H.264 proxy, `jpegdec` for legacy MJPEG).
//!
//! `cargo test -p vodsmith-engine --test preview_bench -- --nocapture`

use std::sync::Arc;
use std::time::{Duration, Instant};

use vodsmith_core::io::{ProjectPaths, load};
use vodsmith_core::time::Ns;
use vodsmith_engine::{AudioOutput, Cmd, EngineConfig, Event, SeekMode, proxy_resolver, spawn};

#[test]
fn preview_bench() {
    let (Some(dir), Some(proxies)) = (
        std::env::var_os("VODSMITH_BENCH_PROJECT"),
        std::env::var_os("VODSMITH_BENCH_PROXIES"),
    ) else {
        eprintln!("skipped: VODSMITH_BENCH_PROJECT / VODSMITH_BENCH_PROXIES not set");
        return;
    };
    let project = Arc::new(load(&ProjectPaths::new(dir)).expect("load project"));
    let fps = project.settings.fps;
    // `RUST_LOG=vodsmith_engine=info` shows which decoders the pipeline uses.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .try_init();
    vodsmith_engine::init().unwrap();

    let t0 = Instant::now();
    let h = spawn(EngineConfig {
        resolver: proxy_resolver(proxies.into()),
        audio: AudioOutput::Fake,
        repaint: None,
    })
    .expect("spawn");
    h.send(Cmd::Load {
        project: project.clone(),
        position: Ns::ZERO,
    });
    let wait = |pred: &dyn Fn(&Event) -> bool, secs: u64| {
        let t = Instant::now();
        loop {
            match h.events().recv_timeout(Duration::from_secs(secs)) {
                Ok(Event::Error(e)) => panic!("engine error: {e}"),
                Ok(e) if pred(&e) => return t.elapsed(),
                Ok(_) => {}
                Err(_) => panic!("timeout"),
            }
        }
    };
    wait(&|e| *e == Event::Loaded, 120);
    let loaded = t0.elapsed();
    while h.frame().seq() == 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
    println!(
        "load+first frame: loaded {loaded:.2?}, frame {:.2?}",
        t0.elapsed()
    );

    let dur = project.timeline_duration();
    for mode in [SeekMode::Fast, SeekMode::Accurate] {
        let mut ms = Vec::new();
        for pct in [50, 3, 91, 27, 64, 12, 77, 40] {
            let to = Ns(dur.0 / 100 * pct + 7_000_000);
            let seq0 = h.frame().seq();
            let t = Instant::now();
            h.send(Cmd::Seek { to, mode });
            while h.frame().seq() <= seq0 {
                assert!(t.elapsed() < Duration::from_secs(20), "seek timed out");
                std::thread::sleep(Duration::from_micros(300));
            }
            ms.push(t.elapsed().as_secs_f64() * 1e3);
            std::thread::sleep(Duration::from_millis(300));
        }
        let mut s = ms.clone();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "seek {mode:?}: median {:.0} ms, max {:.0} ms, all {:?}",
            s[s.len() / 2],
            s[s.len() - 1],
            ms.iter().map(|m| m.round()).collect::<Vec<_>>()
        );
    }

    // 30 s of playback from 10 min in, consuming frames like the UI does.
    h.send(Cmd::Seek {
        to: Ns(600_000_000_000),
        mode: SeekMode::Accurate,
    });
    std::thread::sleep(Duration::from_secs(2));
    let before = h.frame().stats();
    h.send(Cmd::Play);
    let t = Instant::now();
    let (mut shown, mut missing, mut last) = (0u64, 0u64, None::<i64>);
    while t.elapsed() < Duration::from_secs(30) {
        h.frame().take_next(|f| {
            let n = fps.ns_to_frame_round(f.position);
            if let Some(l) = last
                && (2..=5).contains(&(n - l))
            {
                missing += (n - l - 1) as u64;
            }
            last = Some(n);
            shown += 1;
        });
        std::thread::sleep(Duration::from_millis(4));
    }
    h.send(Cmd::Pause);
    let st = h.frame().stats();
    println!(
        "play 30 s: shown {shown} of ~{}, gaps {missing}, dropped {} (overflow {}, catchup {}), late_hist {:?}",
        (30.0 * f64::from(fps.nominal_fps())) as u64,
        st.dropped() - before.dropped(),
        st.overflow_dropped - before.overflow_dropped,
        st.catchup_dropped - before.catchup_dropped,
        st.late_hist
    );
}
