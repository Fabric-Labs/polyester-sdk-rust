//! The clock a read's retry budget is counted on: tokio's. Under the
//! `test-util` feature, a test can count the budget on a clock that moves
//! only by the read's own backoff waits, which are still slept
//! (`test_util::with_backoff_clock`).

use std::time::Duration;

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
