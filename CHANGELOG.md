# Changelog

All notable changes to this crate are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the crate uses
[Semantic Versioning](https://semver.org/).

## [0.2.0] - 2026-12-27

A write is no longer sent again when nobody knows whether the first one went through. Before, a create whose answer was lost could make the record twice.

### Changed

- A write (a create, update, delete, custom method, Custom API `POST`, `PUT`, `PATCH` or `DELETE`, MCP `tools/call` or batch request) goes out once after a 408, 502, 503 or 504. Before, it was sent up to 4 times. Your code now gets the error of the first attempt, sooner and more often.
- That error is the new `Error::UnclearWrite`, and its text says "This write may have gone through, so the record may already exist. Check before you send it again." A write that gets any other 5xx (a plain 500 too), times out, loses its connection, or gets a success response that can't be read fails with it as well. A `match` arm for `Error::Api`, `Error::Timeout`, `Error::Transport` or `Error::Decode` no longer catches these. The error is in `cause`, and `status()`, `api_error()`, `body()`, `is_timeout()` and the other methods work as before.
- An `Idempotency-Key` does not change this. Truto keeps the first answer under the key for 24 hours, errors and a 429 too, so look the record up and then use a new key.
- A 5xx added with `retry_status_codes` is retried for reads only.
- An error body with `truto_write_result: "unclear"` is not retried, whatever its status, also for a read, unless you set `safe_to_retry(true)`.
- A read is retried after a broken connection. Before, it failed at once with `Error::Transport`. The `on_retry` hook then gets `None` as the status.
- A 425 waits for its `Retry-After` header when there is one.
- An error answer whose body breaks off keeps its status, and comes back as an `Error::Api` with an empty body. Before, it was an `Error::Transport`.
- `RequestOptions` has a new public field, `safe_to_retry`. Code that lists every field needs `..Default::default()`.
- The lowest version of `reqwest` is now 0.12.23.

### Added

- `safe_to_retry(true)` on a request, a pager and `RequestOptions` retries a write like a read, for a call that may run twice. `safe_to_retry(false)` treats a read like a write.
- `Error::UnclearWrite` and `Error::is_unclear_write()`.

### Not changed

- Reads are retried after the same statuses as before. So are the `list`, `get` and `download` custom methods, and `initialize` and `tools/list` on an MCP server, which are sent as a `POST`.
- Reads and writes are retried after a 409, 425 or 429, and when no connection was made at all (refused, name not found, a failed TLS handshake). A call that makes several requests to the app can get a 429 for a later one, after an earlier one already wrote. The whole call is then retried. Use `no_retry()` for a write that must never go out twice.
- A timeout is never retried, also while connecting.

## [0.1.0] - 2026-11-05

### Added

- `Client` (`Client::new`, `Client::builder`) with bearer auth, configurable
  base URL, timeout, retries, retry hooks and custom `reqwest::Client`.
- Retries on 408/409/425/429/502/503/504 (plus caller extras) and connection
  errors; `Retry-After` on 429; exponential backoff with full jitter otherwise.
- `truto::Error` with API, timeout, transport, decode and invalid-request
  variants and `is_not_found` / `is_rate_limited` / `is_unauthorized` helpers.
- Cursor `Pager` with `next_page`, `collect_all`, `first` and `into_stream`.
- `qs`-compatible query encoding and a `Query` builder.
- Typed models generated from the OpenAPI spec (`truto::models`), with open
  enums and on-demand union accessors.
- Admin resources (integrated accounts, integrations, environments, tenants,
  sync jobs, workflows, webhooks, datastores, logs, analytics, ...) and the
  Unified, Proxy, Custom and MCP APIs.

### Notes

- Resource-method `body` fields are `Option<Value>`, and nullable header maps hold `Option<String>`, because live integrations send arrays and `null`s there.
- Fixes to the published spec live in `spec/overlay.json` (OpenAPI Overlay), applied when regenerating models.
