use super::*;
use serde_json::json;

fn batch(value: serde_json::Value) -> ClientBatch {
    serde_json::from_value(value).unwrap()
}

fn good() -> serde_json::Value {
    json!({
        "platform": "android",
        "version": "0.1.20",
        "spans": [{
            "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736",
            "span_id": "00f067aa0ba902b7",
            "name": "server call",
            "start_unix_nano": 1_766_000_000_000_000_000u64,
            "end_unix_nano": 1_766_000_000_180_000_000u64,
        }],
    })
}

#[test]
fn a_well_formed_batch_is_accepted() {
    assert!(batch(good()).is_valid());
}

#[test]
fn batches_that_could_carry_personal_data_or_noise_are_refused() {
    let cases: [(&str, serde_json::Value); 8] = [
        ("/platform", json!("toaster")),
        ("/version", json!("0.1 (person@example.com)")),
        ("/spans/0/name", json!("Search for Jane Doe")),
        ("/spans/0/name", json!("https://example.com/?q=x")),
        (
            "/spans/0/trace_id",
            json!("00000000000000000000000000000000"),
        ),
        ("/spans/0/span_id", json!("XYZ")),
        ("/spans/0/end_unix_nano", json!(1)),
        (
            "/spans/0/end_unix_nano",
            json!(1_766_001_000_000_000_000u64),
        ),
    ];
    for (pointer, value) in cases {
        let mut body = good();
        *body.pointer_mut(pointer).unwrap() = value;
        assert!(!batch(body).is_valid(), "{pointer}");
    }
    let mut empty = good();
    empty["spans"] = json!([]);
    assert!(!batch(empty).is_valid());
}

#[test]
fn unknown_fields_are_refused_before_validation() {
    let mut body = good();
    body["spans"][0]["user"] = json!("person@example.com");
    assert!(serde_json::from_value::<ClientBatch>(body).is_err());
    let mut body = good();
    body["url"] = json!("/lists/123");
    assert!(serde_json::from_value::<ClientBatch>(body).is_err());
}

#[test]
fn forwarded_spans_are_otlp_json_under_the_client_service() {
    let otlp = batch(good()).otlp("media-mancer", Some("staging"));
    let resource = &otlp["resourceSpans"][0]["resource"]["attributes"];
    assert_eq!(
        resource,
        &json!([
            {"key": "service.name", "value": {"stringValue": "media-mancer-client"}},
            {"key": "service.version", "value": {"stringValue": "0.1.20"}},
            {"key": "client.platform", "value": {"stringValue": "android"}},
            {"key": "deployment.environment", "value": {"stringValue": "staging"}},
        ])
    );
    let span = &otlp["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["traceId"], "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(span["spanId"], "00f067aa0ba902b7");
    assert_eq!(span["kind"], 3);
    assert_eq!(span["startTimeUnixNano"], "1766000000000000000");
    assert_eq!(span["status"]["code"], 0);
}

#[test]
fn trace_context_is_read_from_the_standard_header() {
    let mut headers = HeaderMap::new();
    headers.insert(
        "traceparent",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
            .parse()
            .unwrap(),
    );
    let context = TraceContextPropagator::new().extract(&HeaderExtractor(&headers));
    let span_context = context.span().span_context().clone();
    assert!(span_context.is_remote());
    assert_eq!(
        span_context.trace_id().to_string(),
        "4bf92f3577b34da6a3ce929d0e0e4736"
    );
    assert_eq!(span_context.span_id().to_string(), "00f067aa0ba902b7");
}
