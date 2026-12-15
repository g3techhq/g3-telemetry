# g3-telemetry

Privacy-safe server telemetry for the g3 apps. Only the events this crate
writes reach the log, each with a small fixed set of fields, as one JSON object
per line on stderr. Dependency events, span fields, `RUST_LOG` and panic
payloads are dropped: any of them can quote a query, a token, an address or a
provider's response, and the host's journal keeps whatever reaches it.

| Event | Fields | Emitted by |
| --- | --- | --- |
| `request_complete` | `route` (the router's pattern), `status`, `outcome`, `duration_ms` | `request_complete` middleware |
| `service_event` | `code`, plus `cause` or `status` when given | `event`, `event_cause`, `event_status` |
| `runtime_panic` | `file`, `line` | the panic hook `init` installs |

g3-platform's Alloy collector forwards exactly these events to Grafana Cloud
and rebuilds each line from the fields above, so nothing else leaves the host.

## Use

```toml
[dependencies]
g3-telemetry = { version = "0.1", optional = true }

[features]
server = ["dep:g3-telemetry"]

[patch.crates-io]
g3-telemetry = { git = "https://github.com/g3techhq/g3-telemetry", branch = "main" }
```

```rust,ignore
g3_telemetry::init();
// Or, to see g3-auth's logged sign-up links in local debug builds:
g3_telemetry::Logger::new().debug_target("g3_auth::email").init();

let app = router.layer(axum::middleware::from_fn(g3_telemetry::request_complete));

g3_telemetry::event("catalog_refresh_failed");
g3_telemetry::event_cause("account_email_failed", "smtp_not_configured");
```

Add `request_complete` as the outermost layer. A middleware that knows better
than the status code (Dioxus sends a server function's deliberate refusal as a
500) calls `Outcome::Refused.mark(&mut response)`.

Codes and causes are `&'static str` on purpose: write literals, or pick from a
fixed list. Never format an error, an input or an account into them.

## License

MIT or Apache-2.0, at your option.
