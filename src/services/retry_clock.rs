//! The clock a read's retry budget is counted on: tokio's. Under the
//! `test-util` feature, a test can count the budget on a clock that moves
//! only by the read's own backoff waits, which are still slept
//! (`test_util::with_backoff_clock`).
//!
//! It also keeps the wall clock an HTTP-date `Retry-After` is counted from,
//! which a test can fix under the same feature (`test_util::with_wall_clock`).

use std::time::{Duration, SystemTime};

/// When a read's first attempt started.
pub(crate) struct Started {
    real: tokio::time::Instant,
    #[cfg(feature = "test-util")]
    backoff: Option<Duration>,
}

pub(crate) fn start() -> Started {
    Started {
        real: tokio::time::Instant::now(),
        #[cfg(feature = "test-util")]
        backoff: backoff::now(),
    }
}

impl Started {
    /// The time since the first attempt.
    pub(crate) fn elapsed(&self) -> Duration {
        #[cfg(feature = "test-util")]
        if let (Some(started), Some(now)) = (self.backoff, backoff::now()) {
            return now.saturating_sub(started);
        }
        self.real.elapsed()
    }
}

/// Waits `wait` between two attempts. On a test's backoff clock the wait is
/// also counted there: it is still slept, so a wait the test measures is real.
pub(crate) async fn sleep(wait: Duration) {
    #[cfg(feature = "test-util")]
    backoff::advance(wait);
    tokio::time::sleep(wait).await;
}

/// The longest wait a `Retry-After` gets from a read's retry or a stream's
/// reconnect: a day. A longer or unrepresentable delay waits this long.
pub(crate) const MAX_RETRY_AFTER_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

/// The wait for a `Retry-After` of `seconds` ([`crate::Error::retry_after`]),
/// at most [`MAX_RETRY_AFTER_WAIT`].
pub(crate) fn retry_after_wait(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds)
        .unwrap_or(MAX_RETRY_AFTER_WAIT)
        .min(MAX_RETRY_AFTER_WAIT)
}

/// The wall clock an HTTP-date `Retry-After` is counted from: the system's,
/// or the one a test fixed for the current scope.
pub(crate) fn wall_now() -> SystemTime {
    #[cfg(all(test, feature = "test-util"))]
    if let Some(now) = ticking::next() {
        return now;
    }
    #[cfg(feature = "test-util")]
    if let Some(now) = wall::now() {
        return now;
    }
    SystemTime::now()
}

#[cfg(feature = "test-util")]
pub(crate) mod wall {
    use std::future::Future;
    use std::time::SystemTime;

    tokio::task_local! {
        static NOW: SystemTime;
    }

    /// The wall time fixed for the current scope; `None` outside one.
    pub(crate) fn now() -> Option<SystemTime> {
        NOW.try_with(|now| *now).ok()
    }

    pub(crate) async fn scope<F: Future>(now: SystemTime, fut: F) -> F::Output {
        NOW.scope(now, fut).await
    }
}

#[cfg(feature = "test-util")]
pub(crate) mod backoff {
    use std::cell::Cell;
    use std::future::Future;
    use std::time::Duration;

    tokio::task_local! {
        static NOW: Cell<Duration>;
    }

    /// The backoff waited so far in the current scope; `None` outside one.
    pub(crate) fn now() -> Option<Duration> {
        NOW.try_with(Cell::get).ok()
    }

    pub(super) fn advance(by: Duration) {
        let _ = NOW.try_with(|now| now.set(now.get().saturating_add(by)));
    }

    pub(crate) async fn scope<F: Future>(fut: F) -> F::Output {
        NOW.scope(Cell::new(Duration::ZERO), fut).await
    }
}

/// A wall clock for the SDK's unit tests that moves on by a step at every
/// read, so a test can tell how often one operation reads the clock.
#[cfg(all(test, feature = "test-util"))]
pub(crate) mod ticking {
    use std::cell::Cell;
    use std::time::{Duration, SystemTime};

    thread_local! {
        static CLOCK: Cell<Option<(SystemTime, Duration)>> = const { Cell::new(None) };
    }

    /// Runs `f` on this thread with a wall clock that reads `start` first,
    /// then `step` later at each read. Returns `f`'s result and the time the
    /// next read would have given.
    pub(crate) fn with<R>(
        start: SystemTime,
        step: Duration,
        f: impl FnOnce() -> R,
    ) -> (R, SystemTime) {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                CLOCK.with(|clock| clock.set(None));
            }
        }
        CLOCK.with(|clock| clock.set(Some((start, step))));
        let _reset = Reset;
        let result = f();
        let next = CLOCK.with(Cell::get).map_or(start, |(next, _)| next);
        (result, next)
    }

    pub(super) fn next() -> Option<SystemTime> {
        CLOCK.with(|clock| {
            let (now, step) = clock.get()?;
            clock.set(Some((now + step, step)));
            Some(now)
        })
    }
}
