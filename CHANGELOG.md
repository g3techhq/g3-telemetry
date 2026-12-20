# Changelog

All notable changes to `g3-telemetry` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.2] - 2026-12-20

### Changed

- `request_complete` writes a line only for refused, failed and slow (1 s or
  more) requests, and one in a hundred of the rest, counted so the sample is
  even. Debug builds still log every request. Each line passed through
  Docker, journald and Alloy, a third of a two-core host's CPU at 1,600 users
  on staging; request rates, errors and latencies now come from the spans
  (g3-platform's Alloy derives them from every request's span, before trace
  sampling). The request's span is unchanged.

## [0.1.1] - 2026-12-19

### Added

- Trace export, when `G3_OTLP_ENDPOINT` is set: a span per request named by
  method and route pattern, continuing the caller's `traceparent`; `trace_id`
  on `request_complete`; `Logger::service` names the service.
- `Traced::traced(name)`: a `db <name>` span around any awaitable, chained on a
  query before `.await`.
- `traceparent()`, for clients that propagate the trace (SurrealDB's SDK).
- `client_spans_router`: receives the page's spans, validates them strictly and
  forwards them to the collector as `<service>-client`.
- `library_event`: other crates' warnings and errors (through `tracing` and
  `log`), counted by module and level, never their text, at most once a minute
  per module.
- `mask_error` and `fault_detail`: a server fault's error text, masked (quoted
  values, record ids, addresses, URLs past the host, long numbers, tokens),
  on the request's span as `error.message` and its log line as `error`.
- The `client` feature: the page traces each server function call through
  `dioxus::fullstack::set_request_hook` and reports `server call` spans with
  its platform and version.

### Changed

- The server half is now the default `server` feature; depend with
  `default-features = false` in builds that need only `client`.

## [0.1.0] - 2026-12-14

### Added

- The privacy-safe logger the g3 apps each carried a copy of, as one crate:
  `init`, `Logger::debug_target`, and the `request_complete` middleware.
- `request_complete` reports an `outcome` (`ok`, `refused`, `fault`), which a
  response can override with `Outcome::mark` (Dioxus sends refusals as 500s).
- A panic hook that logs `runtime_panic` with the file and line only; release
  builds never print the panic's payload.
- `event`, `event_cause` and `event_status`: fixed-word `service_event`s for
  background jobs and providers, replacing unstructured `eprintln!` lines a
  collector could not read.
