//! The warning this SDK logs, once per process, when the server says a newer
//! release of it is available.
//!
//! Every request names this SDK and its version in the
//! [`Polyester-SDK`](crate::user_agent::SDK_HEADER) header. When this version
//! is behind the latest release the environment knows, its answers carry
//! [`LATEST_HEADER`]: the first one logs a warning with
//! [`tracing::warn!`], and nothing is logged again in this process. The
//! header never changes an answer or turns it into an error.
//!
//! Set [`NO_UPDATE_WARNING_ENV`] to `1` (or `true`), or
//! [`Config::update_warning`](crate::Config::update_warning) to `false` on a
//! client, to turn the warning off.

use crate::VERSION;
use std::sync::atomic::{AtomicBool, Ordering};

/// Response header naming the latest release of this SDK, sent only when the
/// calling version is behind it.
pub const LATEST_HEADER: &str = "Polyester-SDK-Latest";

/// Environment variable that turns the update warning off when set to `1`
/// or `true`, for every client in the process.
pub const NO_UPDATE_WARNING_ENV: &str = "POLYESTER_SDK_NO_UPDATE_WARNING";

/// Longest [`LATEST_HEADER`] value read as a version.
const MAX_VERSION_LEN: usize = 64;

/// The process's warning: logged at most once.
static NOTICE: Notice = Notice::new();

/// Logs the update warning for an answer's headers, once per process, unless
/// the client (`enabled`) or [`NO_UPDATE_WARNING_ENV`] turned it off. A
/// client with it off leaves the warning to the next client that has it on.
pub(crate) fn note(headers: &http::HeaderMap, enabled: bool) {
    if !enabled {
        return;
    }
    if let Some(message) = NOTICE.check(headers, env_disabled) {
        tracing::warn!("{message}");
    }
}

/// Whether [`NO_UPDATE_WARNING_ENV`] turns the warning off.
fn env_disabled() -> bool {
    disabled_by(std::env::var(NO_UPDATE_WARNING_ENV).ok().as_deref())
}

/// Whether a value of [`NO_UPDATE_WARNING_ENV`] turns the warning off: `1`
/// or `true`, in any case, around spaces.
fn disabled_by(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        let value = value.trim();
        value == "1" || value.eq_ignore_ascii_case("true")
    })
}

/// The latest release an answer names, when it is a version this SDK can
/// show: printable ASCII without spaces, at most [`MAX_VERSION_LEN`] long,
/// and not this version.
fn latest(headers: &http::HeaderMap) -> Option<&str> {
    let value = headers.get(LATEST_HEADER)?.to_str().ok()?.trim();
    let readable = !value.is_empty()
        && value.len() <= MAX_VERSION_LEN
        && value.bytes().all(|b| b.is_ascii_graphic());
    (readable && value != VERSION).then_some(value)
}

/// The warning for a newer release `latest`.
fn message(latest: &str) -> String {
    format!(
        "polyester-sdk {VERSION} is outdated: {latest} is available. Update with: \
         cargo update -p polyester-sdk (or set polyester-sdk = \"{latest}\" in Cargo.toml)"
    )
}

/// A warning given at most once.
struct Notice {
    warned: AtomicBool,
}

impl Notice {
    const fn new() -> Self {
        Self {
            warned: AtomicBool::new(false),
        }
    }

    /// The warning to log for an answer's headers: the first time they name
    /// a newer release, unless `disabled` says the warning is off.
    fn check(&self, headers: &http::HeaderMap, disabled: impl FnOnce() -> bool) -> Option<String> {
        if self.warned.load(Ordering::Acquire) {
            return None;
        }
        let latest = latest(headers)?;
        if disabled() || self.warned.swap(true, Ordering::AcqRel) {
            return None;
        }
        Some(message(latest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    fn answer(latest: Option<&str>) -> http::HeaderMap {
        let mut headers = http::HeaderMap::new();
        if let Some(latest) = latest {
            headers.insert(LATEST_HEADER, http::HeaderValue::from_str(latest).unwrap());
        }
        headers
    }

    #[test]
    fn warns_once_across_many_answers_naming_a_newer_release() {
        let notice = Notice::new();
        let newer = answer(Some("99.0.0"));
        let first = notice.check(&newer, || false);
        assert_eq!(
            first.as_deref(),
            Some(
                format!(
                    "polyester-sdk {VERSION} is outdated: 99.0.0 is available. Update with: \
                     cargo update -p polyester-sdk (or set polyester-sdk = \"99.0.0\" in Cargo.toml)"
                )
                .as_str()
            )
        );
        for _ in 0..50 {
            assert_eq!(notice.check(&newer, || false), None);
        }
        assert_eq!(notice.check(&answer(Some("100.0.0")), || false), None);
    }

    #[test]
    fn answers_without_the_header_warn_nothing_and_leave_the_warning() {
        let notice = Notice::new();
        for _ in 0..10 {
            assert_eq!(notice.check(&answer(None), || false), None);
        }
        assert!(notice.check(&answer(Some("99.0.0")), || false).is_some());
    }

    #[test]
    fn a_disabled_check_warns_nothing_and_leaves_the_warning() {
        let notice = Notice::new();
        assert_eq!(notice.check(&answer(Some("99.0.0")), || true), None);
        assert!(notice.check(&answer(Some("99.0.0")), || false).is_some());
    }

    #[test]
    fn the_environment_is_read_only_for_an_answer_with_the_header() {
        let notice = Notice::new();
        let reads = AtomicUsize::new(0);
        let disabled = || {
            reads.fetch_add(1, Ordering::SeqCst);
            true
        };
        assert_eq!(notice.check(&answer(None), disabled), None);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn unreadable_or_current_versions_are_ignored() {
        let notice = Notice::new();
        let long = "9".repeat(MAX_VERSION_LEN + 1);
        for value in ["", "   ", "1.0 beta", long.as_str(), VERSION] {
            assert_eq!(
                notice.check(&answer(Some(value)), || false),
                None,
                "{value:?}"
            );
        }
        let mut binary = http::HeaderMap::new();
        binary.insert(
            LATEST_HEADER,
            http::HeaderValue::from_bytes(b"1.0.\xff").unwrap(),
        );
        assert_eq!(notice.check(&binary, || false), None);
        assert!(notice.check(&answer(Some(" 99.0.0 ")), || false).is_some());
    }

    #[test]
    fn the_variable_turns_the_warning_off_for_1_or_true() {
        for value in ["1", "true", "TRUE", " True "] {
            assert!(disabled_by(Some(value)), "{value:?}");
        }
        for value in [None, Some(""), Some("0"), Some("false"), Some("yes")] {
            assert!(!disabled_by(value), "{value:?}");
        }
    }

    /// A `tracing` subscriber that counts warnings and keeps their text.
    #[derive(Default, Clone)]
    struct Warnings(Arc<std::sync::Mutex<Vec<String>>>);

    struct Text<'a>(&'a mut String);

    impl tracing::field::Visit for Text<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                *self.0 = format!("{value:?}");
            }
        }
    }

    impl tracing::Subscriber for Warnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut text = String::new();
            event.record(&mut Text(&mut text));
            self.0.lock().unwrap().push(text);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// The process's own warning, through `tracing`: this is the only test
    /// that takes it.
    #[test]
    fn the_process_logs_one_tracing_warning_and_a_disabled_client_none() {
        let warnings = Warnings::default();
        tracing::subscriber::with_default(warnings.clone(), || {
            let newer = answer(Some("99.0.0"));
            note(&answer(None), true);
            note(&newer, false);
            assert!(warnings.0.lock().unwrap().is_empty());
            for _ in 0..20 {
                note(&newer, true);
            }
        });
        let logged = warnings.0.lock().unwrap().clone();
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert!(
            logged[0].starts_with(&format!("polyester-sdk {VERSION} is outdated: 99.0.0")),
            "{logged:?}"
        );
    }
}
