//! The page side (web and hosted builds): each server function call starts a
//! trace, sends its `traceparent` header, and becomes a `server call` span. The
//! page posts its finished spans to its own server ([`CLIENT_SPANS_PATH`]),
//! which forwards them, so no collector address or token is ever in the page.
//!
//! ```ignore
//! g3_telemetry::client::init(g3_telemetry::client::platform(dioxus::hosted::platform()), env!("CARGO_PKG_VERSION"));
//! dioxus::fullstack::set_request_hook(g3_telemetry::client::request_hook);
//! ```
//!
//! A span holds a random trace id, a span id, a fixed name and two times: no
//! URL, path, argument or account. Builds that are not wasm do nothing.

use std::{any::Any, sync::Arc};

/// Where the page posts spans; the server side's route has the same path.
pub const CLIENT_SPANS_PATH: &str = "/api/g3/telemetry";

/// The platform name to report: the hosted app's operating system (from
/// `dioxus::hosted::platform()`), or `web` in a plain browser.
pub fn platform(hosted: Option<String>) -> &'static str {
    match hosted.as_deref() {
        Some("android") => "android",
        Some("ios") => "ios",
        Some("windows") => "windows",
        Some("macos") => "macos",
        Some("linux") => "linux",
        _ => "web",
    }
}

/// Starts reporting spans as `platform`, at app `version`. Call once at startup,
/// before installing [`request_hook`].
pub fn init(platform: &'static str, version: &'static str) {
    imp::init(platform, version);
}

/// A `dioxus::fullstack::set_request_hook` hook: starts a trace for the call,
/// adds its `traceparent`, and records a `server call` span when the call
/// finishes (when the returned guard is dropped).
pub fn request_hook(
    _method: &http::Method,
    _path: &str,
    headers: &mut http::HeaderMap,
) -> Option<Arc<dyn Any + Send + Sync>> {
    imp::request_hook(headers)
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::{any::Any, sync::Arc};

    pub(super) fn init(_platform: &'static str, _version: &'static str) {}

    pub(super) fn request_hook(
        _headers: &mut http::HeaderMap,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::{
        any::Any,
        sync::{
            Arc, Mutex, OnceLock,
            atomic::{AtomicBool, Ordering},
        },
    };

    use serde::Serialize;
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};

    use super::CLIENT_SPANS_PATH;

    struct Info {
        platform: &'static str,
        version: &'static str,
    }

    static INFO: OnceLock<Info> = OnceLock::new();
    static PENDING: Mutex<Vec<Span>> = Mutex::new(Vec::new());
    static FLUSH_SCHEDULED: AtomicBool = AtomicBool::new(false);
    /// Posted at once when this many are waiting; otherwise a few seconds after
    /// the first, so a burst of calls goes in one request.
    const BATCH: usize = 20;
    const FLUSH_DELAY_MS: i32 = 5_000;

    #[derive(Serialize)]
    struct Span {
        trace_id: String,
        span_id: String,
        name: &'static str,
        start_unix_nano: u64,
        end_unix_nano: u64,
    }

    #[derive(Serialize)]
    struct Batch<'a> {
        platform: &'static str,
        version: &'static str,
        spans: &'a [Span],
    }

    pub(super) fn init(platform: &'static str, version: &'static str) {
        if INFO.set(Info { platform, version }).is_err() {
            return;
        }
        // Spans finished just before the page goes away still get sent.
        if let Some(window) = web_sys::window() {
            let on_hide = Closure::<dyn Fn()>::new(|| flush(true));
            let _ = window
                .add_event_listener_with_callback("pagehide", on_hide.as_ref().unchecked_ref());
            on_hide.forget();
        }
    }

    fn now_unix_nano() -> u64 {
        let Some(performance) = web_sys::window().and_then(|window| window.performance()) else {
            return (js_sys::Date::now() * 1e6) as u64;
        };
        ((performance.time_origin() + performance.now()) * 1e6) as u64
    }

    fn random_hex<const N: usize>() -> Option<String> {
        let mut bytes = [0u8; N];
        web_sys::window()?
            .crypto()
            .ok()?
            .get_random_values_with_u8_array(&mut bytes)
            .ok()?;
        Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    struct Call {
        trace_id: String,
        span_id: String,
        start_unix_nano: u64,
    }

    impl Drop for Call {
        fn drop(&mut self) {
            record(Span {
                trace_id: std::mem::take(&mut self.trace_id),
                span_id: std::mem::take(&mut self.span_id),
                name: "server call",
                start_unix_nano: self.start_unix_nano,
                end_unix_nano: now_unix_nano(),
            });
        }
    }

    pub(super) fn request_hook(
        headers: &mut http::HeaderMap,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        INFO.get()?;
        let trace_id = random_hex::<16>()?;
        let span_id = random_hex::<8>()?;
        let traceparent = format!("00-{trace_id}-{span_id}-01");
        headers.insert("traceparent", traceparent.parse().ok()?);
        Some(Arc::new(Call {
            trace_id,
            span_id,
            start_unix_nano: now_unix_nano(),
        }))
    }

    fn record(span: Span) {
        let waiting = {
            let mut pending = PENDING
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending.push(span);
            pending.len()
        };
        if waiting >= BATCH {
            flush(false);
        } else if !FLUSH_SCHEDULED.swap(true, Ordering::SeqCst) {
            schedule_flush();
        }
    }

    fn schedule_flush() {
        let Some(window) = web_sys::window() else {
            return;
        };
        let callback = Closure::once_into_js(|| flush(false));
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            callback.unchecked_ref(),
            FLUSH_DELAY_MS,
        );
    }

    /// Posts what is waiting. `leaving`: the page is going away, so use
    /// `sendBeacon`, which the browser delivers after the page is gone.
    fn flush(leaving: bool) {
        FLUSH_SCHEDULED.store(false, Ordering::SeqCst);
        let spans = std::mem::take(
            &mut *PENDING
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        let (Some(info), false) = (INFO.get(), spans.is_empty()) else {
            return;
        };
        let Ok(body) = serde_json::to_string(&Batch {
            platform: info.platform,
            version: info.version,
            spans: &spans,
        }) else {
            return;
        };
        let Some(window) = web_sys::window() else {
            return;
        };
        if leaving {
            let options = web_sys::BlobPropertyBag::new();
            options.set_type("application/json");
            let parts = js_sys::Array::of1(&JsValue::from_str(&body));
            if let Ok(blob) = web_sys::Blob::new_with_str_sequence_and_options(&parts, &options) {
                let _ = window
                    .navigator()
                    .send_beacon_with_opt_blob(CLIENT_SPANS_PATH, Some(&blob));
            }
            return;
        }
        let init = web_sys::RequestInit::new();
        init.set_method("POST");
        init.set_body(&JsValue::from_str(&body));
        // `keepalive` is not in web-sys's stable bindings; it lets the request
        // outlive a navigation away from the page.
        let _ = js_sys::Reflect::set(&init, &JsValue::from_str("keepalive"), &JsValue::TRUE);
        let headers = web_sys::Headers::new().ok();
        if let Some(headers) = &headers {
            let _ = headers.set("content-type", "application/json");
            init.set_headers(headers);
        }
        let promise = window.fetch_with_str_and_init(CLIENT_SPANS_PATH, &init);
        // Awaited and dropped: a failed post never surfaces as an unhandled
        // rejection in the console.
        wasm_bindgen_futures::spawn_local(async move {
            let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
        });
    }
}
