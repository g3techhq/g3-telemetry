//! Privacy-safe server telemetry for g3 apps.
//!
//! Only events written in this crate reach the log, each with a small fixed set
//! of fields. Dependency events, span fields, `RUST_LOG` and panic payloads are
//! all dropped, because any of them can quote a query, a token, an address or a
//! provider's response. Everything goes to stderr as one JSON object per line,
//! which a collector (g3-platform's Alloy) forwards by event name.
//!
//! | Event | Fields | Emitted by |
//! | --- | --- | --- |
//! | `request_complete` | `route`, `status`, `outcome`, `duration_ms` | [`request_complete`] |
//! | `service_event` | `code`, and `cause` or `status` when given | [`event`], [`event_cause`], [`event_status`] |
//! | `runtime_panic` | `file`, `line` | the panic hook [`init`] installs |
//!
//! ```no_run
//! # async fn handler() {}
//! use axum::{Router, middleware::from_fn, routing::get};
//!
//! g3_telemetry::init();
//! let app: Router = Router::new()
//!     .route("/api/v1/items/{id}", get(handler))
//!     .layer(from_fn(g3_telemetry::request_complete));
//! g3_telemetry::event("catalog_refresh_failed");
//! ```

use axum::{
    extract::{MatchedPath, Request},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use std::{panic::Location, time::Instant};
use tracing_subscriber::{EnvFilter, fmt::MakeWriter};

/// The `tracing` target of every event this crate writes. An app's own fixed
/// events can use it too: `tracing::info!(target: g3_telemetry::TARGET, ...)`.
pub const TARGET: &str = "g3::telemetry";

/// Installs the logger and the panic hook, with no extra targets. Call once,
/// first thing in the server's `main`.
///
/// # Panics
///
/// When a global `tracing` subscriber is already set.
pub fn init() {
    Logger::new().init();
}

/// Logger settings, for the rare app that needs more than [`init`].
#[derive(Debug, Default)]
pub struct Logger {
    debug_targets: Vec<&'static str>,
}

impl Logger {
    /// The default settings: this crate's events only.
    pub fn new() -> Self {
        Self::default()
    }

    /// Also logs `target` at info in builds with debug assertions, never in a
    /// release build. For local conveniences such as g3-auth's logged sign-up
    /// links (`g3_auth::email`) when no mail provider is set up.
    pub fn debug_target(mut self, target: &'static str) -> Self {
        self.debug_targets.push(target);
        self
    }

    /// Installs the logger and the panic hook.
    ///
    /// # Panics
    ///
    /// When a global `tracing` subscriber is already set.
    pub fn init(self) {
        let filter = directives(&self.debug_targets, cfg!(debug_assertions));
        tracing::subscriber::set_global_default(subscriber(std::io::stderr, &filter))
            // The error's text is fixed by tracing and carries no payload.
            .unwrap_or_else(|_| panic!("Failed to install the privacy-safe runtime logger."));
        install_panic_hook();
    }
}

fn directives(debug_targets: &[&str], debug_build: bool) -> String {
    let mut filter = format!("off,{TARGET}=info");
    if debug_build {
        for target in debug_targets {
            filter.push_str(&format!(",{target}=info"));
        }
    }
    filter
}

fn subscriber<W>(writer: W, filter: &str) -> impl tracing::Subscriber + Send + Sync + use<W>
where
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .json()
        .with_writer(writer)
        // Fixed, never RUST_LOG: a caller-controlled filter must not turn SDK
        // payloads or database diagnostics into retained personal data.
        .with_env_filter(EnvFilter::new(filter))
        .with_current_span(false)
        .with_span_list(false)
        .with_target(false)
        .with_ansi(false)
        .finish()
}

fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        panicked(info.location());
        // The default hook prints the payload, which can quote a query or a
        // provider response. Local debug builds keep it; releases never do.
        if cfg!(debug_assertions) {
            default(info);
        }
    }));
}

fn panicked(location: Option<&Location<'_>>) {
    let (file, line) = location.map_or(("unknown", 0), |location| {
        (short_file(location.file()), location.line())
    });
    tracing::error!(target: TARGET, file, line, "runtime_panic");
}

/// A dependency's source path without the build machine's registry or checkout
/// directories: `tokio-1.54.1/src/runtime/park.rs`.
fn short_file(file: &str) -> &str {
    for marker in [
        "/registry/src/",
        "\\registry\\src\\",
        "/git/checkouts/",
        "\\git\\checkouts\\",
    ] {
        if let Some(start) = file.find(marker) {
            let rest = &file[start + marker.len()..];
            // Skip the index (registry) or repository (checkout) directory.
            let rest = rest
                .find(['/', '\\'])
                .map_or(rest, |slash| &rest[slash + 1..]);
            if marker.contains("checkouts") {
                // ...and the revision directory under it.
                return rest
                    .find(['/', '\\'])
                    .map_or(rest, |slash| &rest[slash + 1..]);
            }
            return rest;
        }
    }
    file
}

/// How a request ended, as `request_complete` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// Answered as asked.
    Ok,
    /// The client's request was refused: invalid input, no session, not found.
    Refused,
    /// The server failed. These are the ones worth an alert.
    Fault,
}

impl Outcome {
    /// The word written to the log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Refused => "refused",
            Self::Fault => "fault",
        }
    }

    /// The outcome a status code implies: 5xx is a fault, 4xx a refusal.
    pub fn of_status(status: StatusCode) -> Self {
        if status.is_server_error() {
            Self::Fault
        } else if status.is_client_error() {
            Self::Refused
        } else {
            Self::Ok
        }
    }

    /// Records this outcome on a response, overriding what its status implies.
    /// For transports whose status says less than the body does: Dioxus sends a
    /// server function's deliberate refusal as a 500 with a 4xx code inside.
    pub fn mark(self, response: &mut Response) {
        response.extensions_mut().insert(self);
    }
}

fn completed(route: &str, status: u16, outcome: Outcome, duration_ms: u64) {
    let outcome = outcome.as_str();
    tracing::info!(target: TARGET, route, status, outcome, duration_ms, "request_complete");
}

/// Axum middleware writing one `request_complete` event per request. Add it as
/// the outermost layer so it sees the final status and any [`Outcome::mark`].
pub async fn request_complete(request: Request, next: Next) -> Response {
    // MatchedPath is the router's source-defined pattern, never the requested
    // URL. In particular it cannot include query strings or route parameters.
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|value| value.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".into());
    let started = Instant::now();
    let response = next.run(request).await;
    let outcome = response
        .extensions()
        .get::<Outcome>()
        .copied()
        .unwrap_or_else(|| Outcome::of_status(response.status()));
    completed(
        &route,
        response.status().as_u16(),
        outcome,
        started.elapsed().as_millis().min(u64::MAX as u128) as u64,
    );
    response
}

/// Something the service noticed outside a request's own outcome: a
/// background job failed, a provider was unreachable. `code` is a literal
/// such as `"catalog_refresh_failed"`, never formatted from an error, an input
/// or an account.
pub fn event(code: &'static str) {
    tracing::info!(target: TARGET, code, "service_event");
}

/// [`event`] with a second fixed word saying why: `("account_email_failed",
/// "smtp_not_configured")`. Both must be literals or chosen from a fixed list.
pub fn event_cause(code: &'static str, cause: &'static str) {
    tracing::info!(target: TARGET, code, cause, "service_event");
}

/// [`event`] with the HTTP status a provider answered (0 when none).
pub fn event_status(code: &'static str, status: u16) {
    tracing::info!(target: TARGET, code, status, "service_event");
}

#[cfg(test)]
mod tests;
