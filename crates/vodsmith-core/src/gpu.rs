//! One process-wide gate for NVENC encode sessions.
//!
//! Proxy encodes (`vodsmith-media`) and exports (`vodsmith-engine`) both open
//! NVENC sessions in the same process, so they share this gate. It is only a
//! counting semaphore (no GStreamer), which is why it lives in core.
//!
//! # Known driver issue
//!
//! Some NVIDIA drivers (seen with 615.78) crash the process when several
//! NVENC sessions run at the same time in it: a worker thread that
//! `libnvcuvid.so.1` starts for a session reads freed memory (SIGSEGV)
//! shortly after a session is destroyed. It is a driver bug, reproducible
//! without VODsmith: plain
//! `videotestsrc is-live=true num-buffers=20 ! queue ! nvh264enc ! fakesink`
//! pipelines on 4 or more threads crashed most runs, while 1 to 3 threads
//! (and two sessions in particular) stayed clean over hundreds of sessions.
//!
//! As a workaround at most [`MAX_NVENC_SESSIONS`] are open at once, and
//! proxy encodes take at most [`MAX_PROXY_SESSIONS`] of them so an export
//! never waits behind a queue of proxies. The job queue already runs one GPU
//! job at a time, but per queue: every open project and each UI test session
//! has its own. This makes it one per process.
//!
//! Both limits can be overridden for drivers without the bug (or ones where
//! even two sessions crash) with the environment variables
//! [`ENV_NVENC_SESSIONS`] and [`ENV_NVENC_PROXY_SESSIONS`] (each at least 1;
//! the proxy limit is capped at the total). They are read once, when the
//! first session is asked for.

use std::sync::{Condvar, LazyLock, Mutex};
use std::time::Duration;

/// Most NVENC sessions open at once in the process, by default.
pub const MAX_NVENC_SESSIONS: usize = 2;
/// Most of those that proxy encodes may hold, by default.
pub const MAX_PROXY_SESSIONS: usize = 1;
/// Overrides [`MAX_NVENC_SESSIONS`] (a number, at least 1).
pub const ENV_NVENC_SESSIONS: &str = "VODSMITH_NVENC_SESSIONS";
/// Overrides [`MAX_PROXY_SESSIONS`] (a number, at least 1).
pub const ENV_NVENC_PROXY_SESSIONS: &str = "VODSMITH_NVENC_PROXY_SESSIONS";

/// Who wants a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    Proxy,
    Export,
}

/// `cancelled()` turned true while waiting for a session.
#[derive(Debug, thiserror::Error)]
#[error("cancelled while waiting for the GPU encoder")]
pub struct Cancelled;

#[derive(Default)]
struct Counts {
    total: usize,
    proxy: usize,
}

/// A counting gate with a total limit and a lower limit for proxies.
pub struct Gate {
    max: usize,
    max_proxy: usize,
    counts: Mutex<Counts>,
    freed: Condvar,
}

impl Gate {
    pub const fn new(max: usize, max_proxy: usize) -> Gate {
        Gate {
            max,
            max_proxy,
            counts: Mutex::new(Counts { total: 0, proxy: 0 }),
            freed: Condvar::new(),
        }
    }

    /// Takes a slot without waiting, if there is one for `who`.
    pub fn try_acquire(&self, who: Holder) -> Option<Permit<'_>> {
        let mut c = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        self.take(&mut c, who).then(|| Permit { gate: self, who })
    }

    /// Waits for a slot for `who`, or until `cancelled()`.
    pub fn acquire(
        &self,
        who: Holder,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Permit<'_>, Cancelled> {
        let mut c = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancelled() {
                return Err(Cancelled);
            }
            if self.take(&mut c, who) {
                return Ok(Permit { gate: self, who });
            }
            c = self
                .freed
                .wait_timeout(c, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn take(&self, c: &mut Counts, who: Holder) -> bool {
        if c.total >= self.max || (who == Holder::Proxy && c.proxy >= self.max_proxy) {
            return false;
        }
        c.total += 1;
        if who == Holder::Proxy {
            c.proxy += 1;
        }
        true
    }

    /// Sessions currently held.
    pub fn open(&self) -> usize {
        self.counts.lock().unwrap_or_else(|e| e.into_inner()).total
    }

    /// Most sessions open at once.
    pub fn limit(&self) -> usize {
        self.max
    }

    /// Most sessions proxy encodes may hold.
    pub fn proxy_limit(&self) -> usize {
        self.max_proxy
    }
}

/// The `(total, proxy)` limits: the defaults, or the environment overrides
/// (`get` looks a variable up).
fn limits(get: impl Fn(&str) -> Option<String>) -> (usize, usize) {
    let read = |name: &str, default: usize| match get(name) {
        None => default,
        Some(v) => match v.trim().parse::<usize>() {
            Ok(n) if n >= 1 => n,
            _ => {
                tracing::warn!("ignoring {name}={v:?}: expected a number of at least 1");
                default
            }
        },
    };
    let max = read(ENV_NVENC_SESSIONS, MAX_NVENC_SESSIONS);
    let proxy = read(ENV_NVENC_PROXY_SESSIONS, MAX_PROXY_SESSIONS).min(max);
    (max, proxy)
}

/// A held slot; freed on drop. Keep it alive until the encoder is gone.
pub struct Permit<'a> {
    gate: &'a Gate,
    who: Holder,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut c = self.gate.counts.lock().unwrap_or_else(|e| e.into_inner());
        c.total -= 1;
        if self.who == Holder::Proxy {
            c.proxy -= 1;
        }
        drop(c);
        // Waiters want different things (a proxy or any): wake them all.
        self.gate.freed.notify_all();
    }
}

static NVENC: LazyLock<Gate> = LazyLock::new(|| {
    let (max, proxy) = limits(|name| std::env::var(name).ok());
    if (max, proxy) != (MAX_NVENC_SESSIONS, MAX_PROXY_SESSIONS) {
        tracing::info!("NVENC sessions: at most {max}, {proxy} of them for proxies");
    }
    Gate::new(max, proxy)
});

/// The process-wide NVENC gate.
pub fn nvenc() -> &'static Gate {
    &NVENC
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn total_limit_holds() {
        let g = Gate::new(2, 2);
        let a = g.try_acquire(Holder::Export).unwrap();
        let _b = g.try_acquire(Holder::Export).unwrap();
        assert!(g.try_acquire(Holder::Export).is_none());
        assert_eq!(g.open(), 2);
        drop(a);
        assert_eq!(g.open(), 1);
        assert!(g.try_acquire(Holder::Export).is_some());
    }

    #[test]
    fn proxies_leave_a_slot_for_an_export() {
        let g = Gate::new(2, 1);
        let _p = g.try_acquire(Holder::Proxy).unwrap();
        assert!(g.try_acquire(Holder::Proxy).is_none(), "one proxy at most");
        let _e = g.try_acquire(Holder::Export).expect("export still fits");
        assert_eq!(g.open(), 2);
    }

    #[test]
    fn a_second_proxy_does_not_take_the_exports_slot_when_one_is_free() {
        let g = Gate::new(2, 1);
        let _e = g.try_acquire(Holder::Export).unwrap();
        let _p = g.try_acquire(Holder::Proxy).unwrap();
        assert!(g.try_acquire(Holder::Export).is_none());
    }

    #[test]
    fn waiters_get_a_slot_when_one_is_freed() {
        let g = Gate::new(1, 1);
        let held = g.try_acquire(Holder::Proxy).unwrap();
        std::thread::scope(|s| {
            let w = s.spawn(|| g.acquire(Holder::Export, &|| false).map(drop));
            std::thread::sleep(Duration::from_millis(250));
            assert!(!w.is_finished(), "must wait while full");
            drop(held);
            w.join().unwrap().unwrap();
        });
        assert_eq!(g.open(), 0);
    }

    #[test]
    fn waiting_can_be_cancelled() {
        let g = Gate::new(1, 1);
        let _held = g.try_acquire(Holder::Export).unwrap();
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let w = s.spawn(|| g.acquire(Holder::Export, &|| stop.load(Ordering::Relaxed)));
            std::thread::sleep(Duration::from_millis(150));
            assert!(!w.is_finished());
            stop.store(true, Ordering::Relaxed);
            assert!(w.join().unwrap().is_err());
        });
        assert!(g.acquire(Holder::Proxy, &|| true).is_err());
    }

    #[test]
    fn the_global_gate_allows_two_sessions_by_default() {
        const { assert!(MAX_NVENC_SESSIONS == 2) };
        const { assert!(MAX_PROXY_SESSIONS < MAX_NVENC_SESSIONS) };
        assert_eq!(limits(|_| None), (2, 1));
        assert!(nvenc().open() <= nvenc().limit());
    }

    #[test]
    fn the_limits_can_be_overridden() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_string())
            }
        };
        assert_eq!(limits(env(&[(ENV_NVENC_SESSIONS, "4")])), (4, 1));
        assert_eq!(
            limits(env(&[
                (ENV_NVENC_SESSIONS, " 3 "),
                (ENV_NVENC_PROXY_SESSIONS, "2")
            ])),
            (3, 2)
        );
        // The proxy share never exceeds the total.
        assert_eq!(
            limits(env(&[
                (ENV_NVENC_SESSIONS, "1"),
                (ENV_NVENC_PROXY_SESSIONS, "5")
            ])),
            (1, 1)
        );
        // Nonsense falls back to the defaults.
        assert_eq!(
            limits(env(&[
                (ENV_NVENC_SESSIONS, "0"),
                (ENV_NVENC_PROXY_SESSIONS, "many")
            ])),
            (2, 1)
        );
    }
}
