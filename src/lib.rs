//! Privacy-safe telemetry for g3 apps.
//!
//! Only events written in this crate reach the log, each with a small fixed set
//! of fields. Dependency events, span fields, `RUST_LOG` and panic payloads are
//! all dropped, because any of them can quote a query, a token, an address or a
//! provider's response. Everything goes to stderr as one JSON object per line,
//! which a collector (g3-platform's Alloy) forwards by event name.
//!
//! | Event | Fields | Emitted by |
//! | --- | --- | --- |
//! | `request_complete` | `route`, `status`, `outcome`, `duration_ms`, `trace_id` when traced, and a fault's masked `error` ([`fault_detail`]) | [`request_complete`] |
//! | `service_event` | `code`, and `cause` or `status` when given | [`event`], [`event_cause`], [`event_status`] |
//! | `runtime_panic` | `file`, `line` | the panic hook [`init`] installs |
//! | `library_event` | `library` (module path), `severity`, `count`; never the message | other crates' warnings and errors, at most once a minute per module |
//!
//! With `G3_OTLP_ENDPOINT` set, the server also exports traces: a span per
//! request (named by method and route pattern, continuing the page's trace), a
//! span per query named with [`Traced::traced`], and the page's own spans,
//! forwarded through [`client_spans_router`]. [`traceparent`] hands the trace
//! on to a client that propagates it, such as SurrealDB's SDK. The `client` feature is the page's
//! half. Spans follow the same rule as the log: no URL, query text, account or
//! body.
//!
//! ```no_run
//! # async fn handler() {}
//! use axum::{Router, middleware::from_fn, routing::get};
//!
//! g3_telemetry::Logger::new().service("my-app", "0.1.0").init();
//! let app: Router = Router::new()
//!     .route("/api/v1/items/{id}", get(handler))
//!     .layer(from_fn(g3_telemetry::request_complete))
//!     .merge(g3_telemetry::client_spans_router());
//! g3_telemetry::event("catalog_refresh_failed");
//! ```

/// The `tracing` target of every event and span this crate writes. An app's own
/// fixed events can use it too: `tracing::info!(target: g3_telemetry::TARGET, ...)`.
pub const TARGET: &str = "g3::telemetry";

#[cfg(feature = "server")]
mod server;
#[cfg(feature = "server")]
pub use server::*;

#[cfg(feature = "server")]
mod library;

#[cfg(feature = "server")]
mod mask;
#[cfg(feature = "server")]
pub use mask::mask_error;

#[cfg(feature = "server")]
mod trace;
#[cfg(feature = "server")]
pub use trace::{
    CLIENT_SPANS_PATH, ClientBatch, ClientSpan, ENDPOINT_VAR, PLATFORMS, client_spans,
    client_spans_router,
};

#[cfg(feature = "client")]
pub mod client;
