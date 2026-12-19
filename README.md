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
g3-telemetry = { version = "0.1.1", default-features = false }

[features]
server = ["g3-telemetry/server"]
web = ["g3-telemetry/client"]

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

## Traces

With `G3_OTLP_ENDPOINT` set (g3-platform's logging overlay sets it to
`http://alloy:4318`), the server also exports traces, from this crate's spans
only:

| Span | Named | Attributes |
| --- | --- | --- |
| a request | `<METHOD> <route pattern>`, continuing the caller's `traceparent` | method, route, status |
| a named query | `db <name>`, from `.traced("<name>")` | `db.system.name`, `db.operation.name` |
| the page's server call | `server call`, forwarded by the server | `client.platform` |

`request_complete` gains a `trace_id`, so a log line links to its trace. Name
the service with `Logger::new().service(name, version)`; `DEPLOY_ENV` becomes
`deployment.environment`.

```rust,ignore
use g3_telemetry::Traced;

let lists = db.query(SQL).bind(("user", user)).traced("lists.mine").await?;
```

`traceparent()` returns the current span's W3C `traceparent` for a client that
passes it on. The g3 apps hand it to SurrealDB's SDK
(`surrealdb::set_trace_context(g3_telemetry::traceparent)`, through a patch
until surrealdb/surrealdb#7746 lands), so SurrealDB's own spans nest under the
request, named or not.

### The page

The `client` feature traces each server function call from the page (web and
hosted builds): a random trace id per call, sent as `traceparent`, and a
`server call` span tagged with the platform and app version. The page posts
its spans to its own server, which validates them and forwards them, so no
collector address or token is in the page.

```rust,ignore
g3_telemetry::client::init(
    g3_telemetry::client::platform(dioxus::hosted::platform()),
    env!("CARGO_PKG_VERSION"),
);
dioxus::fullstack::set_request_hook(g3_telemetry::client::request_hook);
```

On the server, merge `g3_telemetry::client_spans_router()` outside the session
layers. It refuses any batch with unknown fields, names that are not plain
words, malformed ids or impossible timings.

## License

MIT or Apache-2.0, at your option.
