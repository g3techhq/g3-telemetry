//! The server side: the logger, `request_complete`, service events, the panic
//! hook, and (with `G3_OTLP_ENDPOINT` set) trace export.

use axum::{
    extract::{MatchedPath, Request},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use std::{
    future::IntoFuture,
    panic::Location,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
use tracing::{Instrument, instrument::Instrumented};
use tracing_subscriber::{EnvFilter, Layer, fmt::MakeWriter, layer::SubscriberExt};

use crate::TARGET;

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
    service: Option<(&'static str, &'static str)>,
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

    /// Names this service in exported traces: the app's name and version, such
    /// as `(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))`. Traces are
    /// exported only when `G3_OTLP_ENDPOINT` is set; without a name they are
    /// filed under `g3-app`.
    pub fn service(mut self, name: &'static str, version: &'static str) -> Self {
        self.service = Some((name, version));
        self
    }

    /// Installs the logger, the panic hook, the count of other crates'
    /// warnings and errors (`library_event`) and, when `G3_OTLP_ENDPOINT` is
    /// set, trace export.
    ///
    /// # Panics
    ///
    /// When a global `tracing` subscriber is already set.
    pub fn init(self) {
        let filter = directives(&self.debug_targets, cfg!(debug_assertions));
        let (name, version) = self.service.unwrap_or(("g3-app", ""));
        let traces = crate::trace::layer(name, version);
        let subscriber = tracing_subscriber::registry()
            .with(log_layer(std::io::stderr, &filter))
            .with(
                crate::library::LibraryEvents::new(std::io::stderr)
                    .with_filter(tracing_subscriber::filter::LevelFilter::WARN),
            )
            .with(traces);
        // Crates that log through `log`: their warnings and errors reach the
        // count too. Fails harmlessly when another logger is already installed.
        let _ = tracing_log::LogTracer::builder()
            .with_max_level(tracing_log::log::LevelFilter::Warn)
            .init();
        tracing::subscriber::set_global_default(subscriber)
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

/// One JSON line per event this crate writes. Span fields never reach it: spans
/// carry trace attributes, and the log has its own fixed fields.
fn log_layer<S, W>(writer: W, filter: &str) -> impl Layer<S> + Send + Sync + use<S, W>
where
    S: tracing::Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span>,
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    tracing_subscriber::fmt::layer()
        .json()
        .with_writer(writer)
        .with_current_span(false)
        .with_span_list(false)
        .with_target(false)
        .with_ansi(false)
        // Fixed, never RUST_LOG: a caller-controlled filter must not turn SDK
        // payloads or database diagnostics into retained personal data.
        .with_filter(EnvFilter::new(filter))
}

#[cfg(test)]
fn subscriber<W>(writer: W, filter: &str) -> impl tracing::Subscriber + Send + Sync + use<W>
where
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    tracing_subscriber::registry().with(log_layer(writer, filter))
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

/// A fault's error text, masked by [`crate::mask_error`], attached with
/// [`fault_detail`].
#[derive(Clone, Debug)]
struct FaultDetail(String);

/// Attaches a server fault's error text to its response, masked by
/// [`crate::mask_error`]: `request_complete` puts it on the request's span
/// (`error.message`) and log line (`error`). For the middleware that sees the
/// raw failure before the client does, such as an app's `api_errors`.
pub fn fault_detail(response: &mut Response, raw: &str) {
    response
        .extensions_mut()
        .insert(FaultDetail(crate::mask_error(raw)));
}

fn completed(
    route: &str,
    status: u16,
    outcome: Outcome,
    duration_ms: u64,
    trace_id: Option<&str>,
    error: Option<&str>,
) {
    let outcome = outcome.as_str();
    // A trace id is random and new for each request the page makes, so it
    // cannot follow a person across visits; the error is already masked.
    match (trace_id, error) {
        (Some(trace_id), Some(error)) => tracing::info!(
            target: TARGET, route, status, outcome, duration_ms, trace_id, error, "request_complete"
        ),
        (Some(trace_id), None) => tracing::info!(
            target: TARGET, route, status, outcome, duration_ms, trace_id, "request_complete"
        ),
        (None, Some(error)) => tracing::info!(
            target: TARGET, route, status, outcome, duration_ms, error, "request_complete"
        ),
        (None, None) => {
            tracing::info!(target: TARGET, route, status, outcome, duration_ms, "request_complete")
        }
    }
}

/// Axum middleware writing one `request_complete` event per request, and, when
/// traces are exported, the request's server span: named `<METHOD> <route
/// pattern>`, continuing the caller's trace from its `traceparent` header. Add it
/// as the outermost layer so it sees the final status and any [`Outcome::mark`].
pub async fn request_complete(request: Request, next: Next) -> Response {
    // MatchedPath is the router's source-defined pattern, never the requested
    // URL. In particular it cannot include query strings or route parameters.
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|value| value.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".into());
    let method = request.method().clone();
    let span = tracing::info_span!(
        target: TARGET,
        "request",
        otel.name = %format_args!("{method} {route}"),
        otel.kind = "server",
        otel.status_code = tracing::field::Empty,
        http.request.method = %method,
        http.route = %route,
        http.response.status_code = tracing::field::Empty,
        error.message = tracing::field::Empty,
    );
    crate::trace::continue_trace(&span, request.headers());
    let started = Instant::now();
    let response = next.run(request).instrument(span.clone()).await;
    let outcome = response
        .extensions()
        .get::<Outcome>()
        .copied()
        .unwrap_or_else(|| Outcome::of_status(response.status()));
    span.record("http.response.status_code", response.status().as_u16());
    if outcome == Outcome::Fault {
        span.record("otel.status_code", "ERROR");
    }
    let error = response
        .extensions()
        .get::<FaultDetail>()
        .map(|detail| detail.0.clone());
    if let Some(error) = &error {
        span.record("error.message", error.as_str());
    }
    let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    if worth_a_line(outcome, duration_ms, OK_SAMPLE, &OK_SEEN) {
        completed(
            &route,
            response.status().as_u16(),
            outcome,
            duration_ms,
            crate::trace::trace_id(&span).as_deref(),
            error.as_deref(),
        );
    }
    response
}

/// A request at least this slow is always logged.
pub(crate) const SLOW_MS: u64 = 1000;

/// One in this many fast, successful requests is logged in a release build;
/// a debug build logs every one, for local work. Counting requests is the
/// span metrics' job (g3-platform's Alloy derives exact rates, errors and
/// latencies from every request's span), so a line per request only cost
/// the host: each passes through Docker, journald and Alloy.
const OK_SAMPLE: u64 = if cfg!(debug_assertions) { 1 } else { 100 };

static OK_SEEN: AtomicU64 = AtomicU64::new(0);

/// Whether a finished request gets a `request_complete` line: every refusal,
/// fault and slow request, and one in `sample` of the rest, counted rather
/// than random so the sample is even.
pub(crate) fn worth_a_line(
    outcome: Outcome,
    duration_ms: u64,
    sample: u64,
    seen: &AtomicU64,
) -> bool {
    if outcome != Outcome::Ok || duration_ms >= SLOW_MS {
        return true;
    }
    seen.fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(sample.max(1))
}

/// Names a database query in traces: `db.query(..).bind(..).traced("lists.mine").await`.
///
/// The query runs inside a `db lists.mine` client span, so a trace shows the
/// time each query took within its request; with SurrealDB's own telemetry
/// on, the server's spans for it nest underneath. `name` is a literal naming
/// the query, never its text or arguments. An untraced query still appears in
/// traces through SurrealDB's spans, under its request, just without a name.
pub trait Traced: IntoFuture + Sized {
    /// Runs this inside a `db <name>` span when awaited.
    fn traced(self, name: &'static str) -> Instrumented<Self::IntoFuture> {
        let span = tracing::info_span!(
            target: TARGET,
            "db",
            otel.name = %format_args!("db {name}"),
            otel.kind = "client",
            db.system.name = "surrealdb",
            db.operation.name = name,
        );
        self.into_future().instrument(span)
    }
}

impl<Q: IntoFuture> Traced for Q {}

/// The current span's W3C `traceparent`, for a client that sends it on, such
/// as SurrealDB's `set_trace_context` hook: `surrealdb::set_trace_context(g3_telemetry::traceparent)`.
/// `None` outside a trace or with export off.
pub fn traceparent() -> Option<String> {
    crate::trace::traceparent(&tracing::Span::current())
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
#[path = "server_tests.rs"]
mod tests;
