# Changelog

All notable changes to `g3-telemetry` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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
