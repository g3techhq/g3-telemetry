//! `library_event`: how many warnings and errors other crates logged, never
//! what they said.
//!
//! A dependency's message can quote a query, a token, an address or a
//! provider's reply, so the log keeps only which module logged, at which
//! level, and how many times. One line per module and level at most every
//! [`WINDOW`], carrying the count since the last line, so a crate stuck in an
//! error loop cannot flood the log. The detail is in the server's own output
//! while debugging locally.

use std::{
    collections::HashMap,
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};

use tracing::{Event, Level, Subscriber};
use tracing_log::NormalizeEvent;
use tracing_subscriber::{
    Layer,
    fmt::{
        MakeWriter,
        format::Writer,
        time::{FormatTime, SystemTime},
    },
    layer::Context,
};

use crate::TARGET;

/// The shortest gap between two lines for one module and level.
pub(crate) const WINDOW: Duration = Duration::from_secs(60);

struct Tally {
    unreported: u64,
    last_line: Option<Instant>,
}

/// The layer. It writes its own JSON line, the same shape as the log's,
/// because an event emitted from inside another event's dispatch is dropped by
/// tracing.
pub(crate) struct LibraryEvents<W> {
    writer: W,
    tallies: Mutex<HashMap<(String, Level), Tally>>,
}

impl<W> LibraryEvents<W> {
    pub(crate) fn new(writer: W) -> Self {
        Self {
            writer,
            tallies: Mutex::new(HashMap::new()),
        }
    }
}

/// A `tracing` target is a module path from source code, but the `log` crate
/// lets a caller name any target; keep only identifier characters.
fn module(target: &str) -> String {
    target
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == ':' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl<W> LibraryEvents<W>
where
    W: for<'writer> MakeWriter<'writer>,
{
    fn record(&self, target: &str, level: Level, now: Instant) {
        let module = module(target);
        let count = {
            let mut tallies = self
                .tallies
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let tally = tallies.entry((module.clone(), level)).or_insert(Tally {
                unreported: 0,
                last_line: None,
            });
            tally.unreported += 1;
            let due = tally
                .last_line
                .is_none_or(|last| now.duration_since(last) >= WINDOW);
            if !due {
                return;
            }
            tally.last_line = Some(now);
            std::mem::take(&mut tally.unreported)
        };
        let mut timestamp = String::new();
        let _ = SystemTime.format_time(&mut Writer::new(&mut timestamp));
        let line = serde_json::json!({
            "timestamp": timestamp,
            "level": "WARN",
            "fields": {
                "message": "library_event",
                "library": module,
                "severity": level.as_str(),
                "count": count,
            },
        });
        let mut writer = self.writer.make_writer();
        let _ = writeln!(writer, "{line}");
    }
}

impl<S, W> Layer<S> for LibraryEvents<W>
where
    S: Subscriber,
    W: for<'writer> MakeWriter<'writer> + 'static,
{
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let metadata = event.metadata();
        // ERROR sorts below WARN: this keeps warnings and errors.
        if *metadata.level() > Level::WARN || metadata.target().starts_with(TARGET) {
            return;
        }
        // Records bridged from the `log` crate carry their real target in a field.
        let target = event
            .normalized_metadata()
            .map(|normalized| normalized.target().to_owned())
            .unwrap_or_else(|| metadata.target().to_owned());
        self.record(&target, *metadata.level(), Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'writer> MakeWriter<'writer> for Capture {
        type Writer = Capture;

        fn make_writer(&'writer self) -> Self::Writer {
            self.clone()
        }
    }

    fn lines(capture: &Capture) -> Vec<serde_json::Value> {
        String::from_utf8(capture.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn library_warnings_and_errors_are_counted_without_their_text() {
        use tracing_subscriber::layer::SubscriberExt;
        let capture = Capture::default();
        let subscriber = tracing_subscriber::registry().with(LibraryEvents::new(capture.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::error!(target: "surrealdb::engine", email = "leak-canary@example.com", "leak-canary failed");
            tracing::warn!(target: "axum_session::store", "leak-canary token");
            tracing::info!(target: "reqwest", "leak-canary at info is not counted");
            tracing::error!(target: TARGET, "our own events are not counted");
        });
        let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(!text.contains("canary"), "{text}");
        let fields: Vec<_> = lines(&capture)
            .into_iter()
            .map(|line| line["fields"].clone())
            .collect();
        assert_eq!(
            fields,
            [
                serde_json::json!({"message": "library_event", "library": "surrealdb::engine", "severity": "ERROR", "count": 1}),
                serde_json::json!({"message": "library_event", "library": "axum_session::store", "severity": "WARN", "count": 1}),
            ]
        );
    }

    #[test]
    fn a_burst_becomes_one_line_per_window_with_its_count() {
        let capture = Capture::default();
        let layer = LibraryEvents::new(capture.clone());
        let start = Instant::now();
        for _ in 0..5 {
            layer.record("hyper::proto", Level::ERROR, start);
        }
        layer.record(
            "hyper::proto",
            Level::ERROR,
            start + Duration::from_secs(30),
        );
        layer.record("hyper::proto", Level::ERROR, start + WINDOW);
        let counts: Vec<_> = lines(&capture)
            .into_iter()
            .map(|line| line["fields"]["count"].clone())
            .collect();
        // The first right away; the next six (four, the one at 30 s, the one at
        // a minute) together once the window has passed.
        assert_eq!(counts, [serde_json::json!(1), serde_json::json!(6)]);
    }

    #[test]
    fn odd_log_targets_keep_only_identifier_characters() {
        assert_eq!(
            module("my target: jane@example.com"),
            "my_target:_jane_example_com"
        );
        assert_eq!(
            module("hyper_util::client::legacy"),
            "hyper_util::client::legacy"
        );
    }
}
