use super::*;
use serde_json::{Value, json};
use std::{
    io::Write,
    sync::{Arc, Mutex},
};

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

impl Capture {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn events(&self) -> Vec<Value> {
        self.text()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

fn captured(debug_targets: &[&str], debug_build: bool, body: impl FnOnce()) -> Capture {
    let capture = Capture::default();
    let filter = directives(debug_targets, debug_build);
    tracing::subscriber::with_default(subscriber(capture.clone(), &filter), body);
    capture
}

#[test]
fn sdk_events_and_surrounding_private_span_fields_never_enter_telemetry() {
    let capture = captured(&[], true, || {
        tracing::error!(target: "surrealdb", query = "query-canary", "error-canary");
        tracing::warn!(target: "reqwest", token = "token-canary", "provider-canary");
        let span = tracing::info_span!(target: TARGET, "private-canary", user = "user-canary");
        let _entered = span.enter();
        completed("/api/v1/profile/{id}", 200, Outcome::Ok, 12, None, None);
    });
    assert!(!capture.text().contains("canary"), "{}", capture.text());
    let events = capture.events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0]["fields"],
        json!({"message":"request_complete", "route":"/api/v1/profile/{id}", "status":200,
            "outcome":"ok", "duration_ms":12})
    );
    assert!(events[0].get("span").is_none());
    assert!(events[0].get("spans").is_none());
}

#[test]
fn service_events_have_a_small_fixed_field_set() {
    let capture = captured(&[], false, || {
        event("catalog_refresh_failed");
        event_cause("account_email_failed", "smtp_not_configured");
        event_status("report_alert_failed", 502);
    });
    let fields: Vec<_> = capture
        .events()
        .into_iter()
        .map(|event| event["fields"].clone())
        .collect();
    assert_eq!(
        fields,
        [
            json!({"message":"service_event", "code":"catalog_refresh_failed"}),
            json!({"message":"service_event", "code":"account_email_failed",
                "cause":"smtp_not_configured"}),
            json!({"message":"service_event", "code":"report_alert_failed", "status":502}),
        ]
    );
}

#[test]
fn panics_record_only_where_they_happened() {
    let location = Location::caller();
    let capture = captured(&[], false, || panicked(Some(location)));
    let events = capture.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["level"], "ERROR");
    assert_eq!(
        events[0]["fields"],
        json!({"message":"runtime_panic", "file": location.file(), "line": location.line()})
    );
}

#[test]
fn panic_files_drop_the_build_machines_directories() {
    for (file, short) in [
        ("src/main.rs", "src/main.rs"),
        (
            "/usr/local/cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.54.1/src/park.rs",
            "tokio-1.54.1/src/park.rs",
        ),
        (
            "C:\\Users\\builder\\.cargo\\registry\\src\\index.crates.io-1949cf8c\\axum-0.8.9\\src\\lib.rs",
            "axum-0.8.9\\src\\lib.rs",
        ),
        (
            "/usr/local/cargo/git/checkouts/g3-auth-0123456789abcdef/1a2b3c4/src/email/mailer.rs",
            "src/email/mailer.rs",
        ),
    ] {
        assert_eq!(short_file(file), short, "{file}");
    }
}

#[test]
fn debug_targets_are_logged_only_in_debug_builds() {
    let log = || tracing::info!(target: "g3_auth::email", "sign-up link");
    assert!(
        captured(&["g3_auth::email"], true, log)
            .text()
            .contains("sign-up link")
    );
    assert!(captured(&["g3_auth::email"], false, log).text().is_empty());
}

#[test]
fn outcomes_follow_the_status_unless_marked() {
    assert_eq!(Outcome::of_status(StatusCode::OK), Outcome::Ok);
    assert_eq!(Outcome::of_status(StatusCode::FOUND), Outcome::Ok);
    assert_eq!(
        Outcome::of_status(StatusCode::UNAUTHORIZED),
        Outcome::Refused
    );
    assert_eq!(Outcome::of_status(StatusCode::BAD_GATEWAY), Outcome::Fault);
}

async fn serve(app: axum::Router, request: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = request.replace("{address}", &address.to_string());
    connection.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        connection.read_to_end(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    task.abort();
    String::from_utf8(response).unwrap()
}

fn traced(app: axum::Router, capture: &Capture) -> axum::Router {
    use axum::middleware::from_fn;
    use tracing::instrument::WithSubscriber;
    let dispatch = tracing::Dispatch::new(subscriber(capture.clone(), &directives(&[], false)));
    app.layer(from_fn(move |request: Request, next: Next| {
        request_complete(request, next).with_subscriber(dispatch.clone())
    }))
}

#[tokio::test]
async fn request_events_use_patterns_without_parameter_query_or_header_values() {
    use axum::routing::get;
    let capture = Capture::default();
    let app = traced(
        axum::Router::new().route("/api/v1/profile/{id}", get(|| async { "ok" })),
        &capture,
    );
    let response = serve(
        app,
        "GET /api/v1/profile/person-canary?email=email-canary HTTP/1.1\r\nHost: {address}\r\n\
         Authorization: Bearer token-canary\r\nCookie: session=cookie-canary\r\n\
         Connection: close\r\n\r\n"
            .into(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(!capture.text().contains("canary"), "{}", capture.text());
    let fields = &capture.events()[0]["fields"];
    assert_eq!(fields["route"], "/api/v1/profile/{id}");
    assert_eq!(fields["status"], 200);
    assert_eq!(fields["outcome"], "ok");
}

#[tokio::test]
async fn a_marked_outcome_overrides_the_status() {
    use axum::{response::IntoResponse, routing::get};
    let capture = Capture::default();
    let refused = || async {
        let mut response = (StatusCode::INTERNAL_SERVER_ERROR, "refusal").into_response();
        Outcome::Refused.mark(&mut response);
        response
    };
    let failed = || async { StatusCode::INTERNAL_SERVER_ERROR };
    let app = axum::Router::new()
        .route("/refused", get(refused))
        .route("/failed", get(failed));
    let app = traced(app, &capture);
    for path in ["/refused", "/failed", "/missing"] {
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: {{address}}\r\nConnection: close\r\n\r\n");
        serve(app.clone(), request).await;
    }
    let outcomes: Vec<_> = capture
        .events()
        .into_iter()
        .map(|event| {
            (
                event["fields"]["route"].clone(),
                event["fields"]["outcome"].clone(),
            )
        })
        .collect();
    assert_eq!(
        outcomes,
        [
            (json!("/refused"), json!("refused")),
            (json!("/failed"), json!("fault")),
            (json!("unmatched"), json!("refused")),
        ]
    );
}

#[tokio::test]
async fn a_fault_detail_reaches_the_log_masked() {
    use axum::{response::IntoResponse, routing::get};
    let capture = Capture::default();
    let failed = || async {
        let mut response = StatusCode::INTERNAL_SERVER_ERROR.into_response();
        fault_detail(
            &mut response,
            "Database index `email_u` already contains 'leak-canary@example.com', with record `user:leakcanary`",
        );
        response
    };
    let app = traced(axum::Router::new().route("/failed", get(failed)), &capture);
    serve(
        app,
        "GET /failed HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n".into(),
    )
    .await;
    assert!(!capture.text().contains("canary"), "{}", capture.text());
    let fields = &capture.events()[0]["fields"];
    assert_eq!(fields["outcome"], "fault");
    assert_eq!(
        fields["error"],
        "Database index `email_u` already contains '…', with record `user:…`"
    );
}

#[test]
fn only_refusals_faults_slow_requests_and_a_sample_get_a_line() {
    use std::sync::atomic::AtomicU64;

    let seen = AtomicU64::new(0);
    let fast_ok: usize = (0..1000)
        .filter(|_| worth_a_line(Outcome::Ok, 5, 100, &seen))
        .count();
    assert_eq!(fast_ok, 10, "one in a hundred fast successes");
    for outcome in [Outcome::Refused, Outcome::Fault] {
        assert!(
            (0..50).all(|_| worth_a_line(outcome, 5, 100, &seen)),
            "{outcome:?}"
        );
    }
    assert!(
        (0..50).all(|_| worth_a_line(Outcome::Ok, SLOW_MS, 100, &seen)),
        "slow"
    );
    let every = AtomicU64::new(0);
    assert!(
        (0..50).all(|_| worth_a_line(Outcome::Ok, 5, 1, &every)),
        "a sample of one logs all"
    );
}
