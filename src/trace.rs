//! Trace export (server): spans from this crate only, to an OTLP collector at
//! `G3_OTLP_ENDPOINT`, and the page's spans forwarded on its behalf.
//!
//! Spans carry the same kind of data as the log: route patterns, literal query
//! names, methods, statuses. Never a URL, a query's text, an account or a body.
//! The collector (g3-platform's Alloy) applies an allow-list again.

use std::sync::{OnceLock, mpsc};

use axum::{Json, Router, http::HeaderMap, http::StatusCode, routing::post};
use opentelemetry::{
    KeyValue,
    propagation::{Extractor, TextMapPropagator},
    trace::{TraceContextExt, TracerProvider as _},
};
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::{Resource, propagation::TraceContextPropagator, trace::SdkTracerProvider};
use serde::Deserialize;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{Layer, filter::filter_fn, registry::LookupSpan};

use crate::TARGET;

/// The collector's base URL, such as `http://alloy:4318`. Unset or empty: no
/// traces are exported and nothing below does any work.
pub const ENDPOINT_VAR: &str = "G3_OTLP_ENDPOINT";

/// Where the page posts its spans (see the `client` feature). Under `/api` so a
/// hosted app's local proxy forwards it to the server like any server function.
pub const CLIENT_SPANS_PATH: &str = "/api/g3/telemetry";

struct Active {
    endpoint: String,
    service: String,
    environment: Option<String>,
    /// Kept so the batch processor lives as long as the process.
    _provider: SdkTracerProvider,
}

static ACTIVE: OnceLock<Active> = OnceLock::new();

fn environment() -> Option<String> {
    std::env::var("DEPLOY_ENV")
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// The OpenTelemetry layer, when `G3_OTLP_ENDPOINT` is set. It sees only this
/// crate's spans and events, never a dependency's.
pub(crate) fn layer<S>(service: &'static str, version: &'static str) -> Option<impl Layer<S>>
where
    S: tracing::Subscriber + for<'span> LookupSpan<'span>,
{
    let endpoint = std::env::var(ENDPOINT_VAR).ok()?;
    let endpoint = endpoint.trim().trim_end_matches('/').to_owned();
    if endpoint.is_empty() {
        return None;
    }
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_endpoint(format!("{endpoint}/v1/traces"))
        .build()
        // A misconfigured exporter turns tracing off; the log keeps working.
        .ok()?;
    let mut resource = Resource::builder().with_service_name(service);
    if !version.is_empty() {
        resource = resource.with_attribute(KeyValue::new("service.version", version));
    }
    if let Some(environment) = environment() {
        resource = resource.with_attribute(KeyValue::new("deployment.environment", environment));
    }
    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(resource.build())
        .build();
    let tracer = provider.tracer("g3-telemetry");
    let _ = ACTIVE.set(Active {
        endpoint,
        service: service.to_owned(),
        environment: environment(),
        _provider: provider,
    });
    Some(
        tracing_opentelemetry::layer()
            .with_tracer(tracer)
            .with_filter(filter_fn(|metadata| metadata.target() == TARGET)),
    )
}

struct HeaderExtractor<'a>(&'a HeaderMap);

impl Extractor for HeaderExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|value| value.to_str().ok())
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(|name| name.as_str()).collect()
    }
}

/// Makes `span` continue the trace a `traceparent` header names, as the child
/// of the caller's span. Without the header, or with export off, `span` starts
/// its own trace (or none).
pub(crate) fn continue_trace(span: &tracing::Span, headers: &HeaderMap) {
    if ACTIVE.get().is_none() {
        return;
    }
    let context = TraceContextPropagator::new().extract(&HeaderExtractor(headers));
    if context.span().span_context().is_valid() {
        let _ = span.set_parent(context);
    }
}

/// The trace id of `span`, when traces are exported.
pub(crate) fn trace_id(span: &tracing::Span) -> Option<String> {
    ACTIVE.get()?;
    let context = span.context();
    let span_context = context.span().span_context().clone();
    span_context
        .is_valid()
        .then(|| span_context.trace_id().to_string())
}

/// The W3C `traceparent` of `span`, when traces are exported.
pub(crate) fn traceparent(span: &tracing::Span) -> Option<String> {
    ACTIVE.get()?;
    let mut carrier = std::collections::HashMap::new();
    TraceContextPropagator::new().inject_context(&span.context(), &mut carrier);
    carrier.remove("traceparent")
}

/// The platforms a page may report: `dioxus::hosted::platform()`'s names, or
/// `web` in a browser.
pub const PLATFORMS: [&str; 6] = ["web", "android", "ios", "windows", "macos", "linux"];

/// What the page posts to [`CLIENT_SPANS_PATH`]: its platform and app version,
/// and the spans it finished since the last post.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientBatch {
    platform: String,
    version: String,
    spans: Vec<ClientSpan>,
}

/// One finished span from the page.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientSpan {
    trace_id: String,
    span_id: String,
    name: String,
    start_unix_nano: u64,
    end_unix_nano: u64,
    #[serde(default)]
    error: bool,
}

const MAX_SPANS: usize = 100;
/// Ten minutes: a longer client span is a clock jump, not a measurement.
const MAX_DURATION_NANOS: u64 = 600_000_000_000;

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && value.bytes().any(|byte| byte != b'0')
}

/// Span names are words the page's code chose ("server call"), never text a
/// person typed: lower case, digits, spaces, dots, dashes and underscores.
fn is_span_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 48
        && value.starts_with(|c: char| c.is_ascii_lowercase())
        && value
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b' ' | b'.' | b'_' | b'-'))
}

fn is_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-'))
}

impl ClientBatch {
    fn is_valid(&self) -> bool {
        PLATFORMS.contains(&self.platform.as_str())
            && is_version(&self.version)
            && !self.spans.is_empty()
            && self.spans.len() <= MAX_SPANS
            && self.spans.iter().all(|span| {
                is_hex(&span.trace_id, 32)
                    && is_hex(&span.span_id, 16)
                    && is_span_name(&span.name)
                    && span.end_unix_nano >= span.start_unix_nano
                    && span.end_unix_nano - span.start_unix_nano <= MAX_DURATION_NANOS
            })
    }

    /// The batch as an OTLP/JSON export request, under `<service>-client`.
    fn otlp(&self, service: &str, environment: Option<&str>) -> serde_json::Value {
        let attribute = |key: &str, value: &str| serde_json::json!({"key": key, "value": {"stringValue": value}});
        let mut resource = vec![
            attribute("service.name", &format!("{service}-client")),
            attribute("service.version", &self.version),
            attribute("client.platform", &self.platform),
        ];
        if let Some(environment) = environment {
            resource.push(attribute("deployment.environment", environment));
        }
        let spans: Vec<_> = self
            .spans
            .iter()
            .map(|span| {
                serde_json::json!({
                    "traceId": span.trace_id,
                    "spanId": span.span_id,
                    "name": span.name,
                    // SPAN_KIND_CLIENT: the page calling its server.
                    "kind": 3,
                    "startTimeUnixNano": span.start_unix_nano.to_string(),
                    "endTimeUnixNano": span.end_unix_nano.to_string(),
                    "attributes": [attribute("client.platform", &self.platform)],
                    // STATUS_CODE_ERROR or STATUS_CODE_UNSET.
                    "status": {"code": if span.error { 2 } else { 0 }},
                })
            })
            .collect();
        serde_json::json!({
            "resourceSpans": [{
                "resource": {"attributes": resource},
                "scopeSpans": [{"scope": {"name": "g3-telemetry-client"}, "spans": spans}],
            }]
        })
    }
}

/// Posts forwarded batches from one background thread, so a request never
/// waits on the collector and no async runtime is assumed.
fn forwarder() -> &'static mpsc::Sender<serde_json::Value> {
    static SENDER: OnceLock<mpsc::Sender<serde_json::Value>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<serde_json::Value>();
        let url = ACTIVE
            .get()
            .map(|active| format!("{}/v1/traces", active.endpoint));
        std::thread::Builder::new()
            .name("g3-telemetry-client-spans".into())
            .spawn(move || {
                let Some(url) = url else { return };
                let client = reqwest::blocking::Client::new();
                for body in receiver {
                    // Lost spans are acceptable; a failure is not worth a log line
                    // that would repeat for every batch while the collector is down.
                    let _ = client.post(&url).json(&body).send();
                }
            })
            .expect("spawning the client span forwarder");
        sender
    })
}

/// Receives the page's spans (`POST` [`CLIENT_SPANS_PATH`]) and forwards them
/// to the collector as `<service>-client`. A batch that breaks any rule is
/// refused whole; with trace export off, batches are accepted and dropped.
pub async fn client_spans(Json(batch): Json<ClientBatch>) -> StatusCode {
    if !batch.is_valid() {
        return StatusCode::BAD_REQUEST;
    }
    let Some(active) = ACTIVE.get() else {
        return StatusCode::NO_CONTENT;
    };
    let _ = forwarder().send(batch.otlp(&active.service, active.environment.as_deref()));
    StatusCode::ACCEPTED
}

/// The [`client_spans`] route. Merge it outside session and auth layers: signed
/// out pages make server calls too, and the batch carries no account.
pub fn client_spans_router<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new().route(CLIENT_SPANS_PATH, post(client_spans))
}

#[cfg(test)]
#[path = "trace_tests.rs"]
mod tests;
