# `nakd`

`nakd` serves signed `.nak` apps and static files over `nak://` using QUIC and TLS 1.3 over TCP. Run `nakd` standalone with `--upstream` backends, or embed `nakd::run` inside a Rust binary with `nakd::Router`.

Generate local API documentation for `nakd` from the repository root:

```bash
cargo doc --no-deps -p nakd --open
```

## 1. Embedded Rust Server (`nakd::Router`)

Depend on `nakd` from a standard Rust binary crate:

```toml
[dependencies]
nakd = { path = "../nakd" }
```

Register `.query`, `.action`, and `.stream` routes on `Router` and pass it to `nakd::run`:

```rust
use std::process::ExitCode;
use nakd::{AppError, CONTENT_UTF8, Reply, Request, Router, StreamWriter};

fn main() -> ExitCode {
    let notes = Router::new()
        .query("/", |_req: &Request| Ok(Reply::text("hello")))
        .action("/items", |req: &Request| {
            if req.body().is_empty() {
                return Err(AppError::new(400).with_body(CONTENT_UTF8, "empty item"));
            }
            Ok(Reply::bytes(req.body().clone()))
        })
        .stream("/events", CONTENT_UTF8, |_req, writer: StreamWriter| {
            let _ = writer.try_send_msg("ready");
            Ok(())
        });

    let router = Router::new().app("notes", notes);
    nakd::run(std::env::args_os(), router)
}
```

Routes on the top `Router` serve `index.nak`, while `.app("notes", sub)` mounts routes for `notes.nak`. Unmatched `QUERY` calls fall through to static files inside the served folder. Unmatched `ACTION` and `STREAM` calls answer `NotFound`. Run your binary with the flags of `nakd`, such as `--key dev.key <dir>`.

## 2. Upstream Backend Protocol (`--upstream` and `--static`)

`nakd --upstream` forwards requests over a local TCP or Unix stream socket using little-endian `nak/1` framing. Upstream sockets run without TLS and omit the 8-byte TCP multiplexer header. Any language with sockets and binary struct packing can serve `Query`, `Action`, `Stream`, and `ui.image_path`.

Pass `--upstream <spec>` to `nakd` (at most one upstream per app, separate from `Router` on that app):

* `<addr>` forwards every request of the root app (`index.nak`).
* `/prefix=<addr>` forwards root requests at `/prefix` or `/prefix/...`, and serves other `QUERY` paths from `<dir>`.
* `<slug>=<addr>` forwards every request of `<slug>.nak` and hides `<dir>/<slug>` from the static file reader.
* `<slug>:/prefix=<addr>` forwards `<slug>.nak` requests under `/prefix` and serves other `QUERY` paths from `<dir>/<slug>/`.

Pair `<addr>` or `<slug>=<addr>` with repeatable `--static [slug:]/prefix` to serve static subdirectories directly from `nakd`:

* `--static /assets` alongside `--upstream <addr>` serves `/assets/...` on `index.nak` straight from `<dir>/assets/`.
* `--static gallery:/photos` alongside `--upstream gallery=<addr>` serves `/photos/...` on `gallery.nak` from `<dir>/gallery/photos/`.

Under a `--static` prefix:

* `QUERY` calls read files inside the folder of the prefix, and `ACTION` and `STREAM` calls answer `NotFound`.
* A path that leaves that folder through `..` or a link answers `NotFound`.
* Requests of other apps still find `<dir>/<slug>` hidden, the folder of the prefix included.
* The route of an app that declares `prefetch_route = true` gets no reply behind the image.

Startup fails on a `--static` whose app has no `--upstream` without a prefix. It also fails on two prefixes of one app where one contains the other.

`<addr>` is an IP literal with a non-zero port (`127.0.0.1:9001` or `[::1]:9001`) or `unix:/absolute/path` on Unix.

The client sends the slug apart from the route, so the upstream receives the route without `/<slug>`. Opening `nak://host/gallery/album?tag=cats` on `gallery.nak` sends `/album?tag=cats` to the upstream. Apps declaring `prefetch_route = true` trigger a parallel `WIRE_OP_QUERY` (`body_len = 0`) when their route hits `--upstream`.

## 3. Request Layout (`nakd` to Upstream)

Each request starts with a 16-byte little-endian `RequestHeader` (Python `struct` format `"<BBHHHHHI"`):

| Byte range | Field | Type | Value on upstream hop |
| :--- | :--- | :--- | :--- |
| `0..1` | `wire_version` | `u8` | `1` (`NAK1_WIRE_VERSION`) |
| `1..2` | `wire_op` | `u8` | `4` = `WIRE_OP_QUERY`, `5` = `WIRE_OP_ACTION`, `6` = `WIRE_OP_STREAM` |
| `2..4` | `flags` | `u16` | `0` |
| `4..6` | `content_type` | `u16` | The content type the client sent, `CONTENT_*` (`0` Bytes, `1` Utf8, `2` Pod, `3` Postcard, `4` Json, or custom tag) |
| `6..8` | `slug_len` | `u16` | `0` (stripped before forwarding) |
| `8..10` | `path_len` | `u16` | `1..=4096` |
| `10..12` | `meta_len` | `u16` | `0..=4352` (`MAX_UPSTREAM_META_LEN`) |
| `12..16` | `body_len` | `u32` | `0..=16_777_216` (`16 MiB`, `0` on `WIRE_OP_QUERY`) |

Three sections follow those 16 bytes back-to-back:

1. `path` (`path_len` bytes) holds the UTF-8 route starting with `/`, including optional `?query` without `#fragment`.
2. `meta` (`meta_len` bytes) packs up to 34 `[key_len: u16 LE, val_len: u16 LE, key, val]` pairs (`"<HH"` prefix). Client keys use `a-z`, `0-9` and `-`, and cannot start with `nak-`. `nakd` appends two gateway keys:
   * `nak-client-ip` carries the canonical remote client IP (`"198.51.100.7"` or `"2001:db8::1"`) on every request.
   * `nak-early-data` equals `"1"` on replayable 0-RTT `WIRE_OP_QUERY` calls and stays absent on 1-RTT calls.
3. `body` (`body_len` bytes) holds the raw request payload.

## 4. Response Layout (Upstream to `nakd`)

Write one 12-byte little-endian `ResponseHeader` (Python `struct` format `"<BBHII"`), followed immediately by the response body:

| Byte range | Field | Type | Meaning |
| :--- | :--- | :--- | :--- |
| `0..1` | `outcome` | `u8` | `0` = `OUTCOME_OK`, `1` = `OUTCOME_APP_ERROR`, `2` = `OUTCOME_GATEWAY_ERROR`, `3` = `OUTCOME_RETRY_1RTT` |
| `1..2` | `reserved` | `u8` | `0` (`nakd` fails non-zero values with `ProtocolError`) |
| `2..4` | `content_type` | `u16` | `0` = Bytes, `1` = Utf8, `2` = Pod, `3` = Postcard, `4` = Json (or custom tag) |
| `4..8` | `code` | `u32` | App status code on `0` and `1`, or server `TRANSPORT_ERR_*` code on `2` |
| `8..12` | `body_len_hint` | `u32` | Exact body byte length, or `0xFFFF_FFFF` when streaming or unknown upfront |

### Outcomes and Error Codes

* `OUTCOME_OK` (`0`) delivers the body, `content_type`, and `code` to `Query`, `Action`, `Stream`, or `ui.image_path`.
* `OUTCOME_APP_ERROR` (`1`) surfaces `NetError::App(code)` and delivers the error body to `Query::fetch`, `Action`, or `Stream`. Under `Query::fetch_swr`, the client drops the error body so stale `Ok` data remains intact.
* `OUTCOME_GATEWAY_ERROR` (`2`) reports an infrastructure or rate-limit failure using a server `TRANSPORT_ERR_*` `code`:
  * Input and quota codes are `1` `InvalidArg`, `2` `TooManyOps`, `7` `Oversized`, `11` `RateLimited`, and `15` `RequestTooLarge`.
  * Wire codes are `3` `Busy`, `5` `ConnectFailed`, `6` `Timeout`, `8` `ResetOrTruncated`, `9` `NotFound`, `10` `UpstreamUnavailable`, and `12` `ProtocolError`.
  * Clients retry `QUERY` on `3` (`Busy`), while `nakd` rewrites `3` on `ACTION` to `10` (`UpstreamUnavailable`).
  * Client-local codes (`4`, `13`, `14`) are invalid from an upstream and fail with `ProtocolError`.
* `OUTCOME_RETRY_1RTT` (`3`) requires `body_len_hint == 0` and `nak-early-data == "1"`, asking the client to resend over 1-RTT.

### Body Length, Limits, and Streaming

* Finite unary replies (`body_len_hint < 0xFFFF_FFFF`) write exact `body_len_hint` bytes after the header. `nakd` caps unary responses at `512 MiB` (`ui.image_path`), while guest `Query` and `Action` buffers cap at `16 MiB`. Writing past `body_len_hint` closes the socket and records an upstream failure.
* Unknown-length unary replies (`body_len_hint == 0xFFFF_FFFF`) write up to `512 MiB` and close the write half (EOF) to finish. Prefer a finite `body_len_hint` on `QUERY` to keep the socket pooled and let `Query` auto-resize past `32 KiB`.
* Server-pushed streams (`WIRE_OP_STREAM` with `OUTCOME_OK` and `body_len_hint == 0xFFFF_FFFF`) lift the `512 MiB` cap and `60 s` timer:
  * Write raw payload batches for `Stream::next_chunk`.
  * Prefix each message with its 4-byte little-endian length (`struct.pack("<I", len(msg)) + msg`) for `Stream::next_msg`.
  * Close the socket write half (EOF) to end the stream cleanly.

## 5. Connection Reuse, Timeouts, and Socket Close Rules

* `nakd` dials within `5 s` and applies a `60 s` progress timeout to unary calls and stream headers.
* `WIRE_OP_QUERY` reuses idle pooled sockets for up to `25 s` and redials once on stale EOF.
* `--max-upstream-sockets` bounds the upstream sockets open at once.
* `WIRE_OP_ACTION` and `WIRE_OP_STREAM` open fresh sockets, and exact-length `ACTION` sockets join the `QUERY` pool afterward.
* Read all `body_len` request bytes before reading the next `RequestHeader` on a pooled socket.
* Loop reading requests until EOF on sockets whose responses used a finite `body_len_hint`.
* Before rejecting a large `ACTION` early, drain `body_len` bytes or call `shutdown(SHUT_WR)` and read until EOF. Closing with unread bytes in the OS receive buffer sends a TCP `RST` that drops your response.
* `nakd` closes a cancelled or evicted TCP socket with `SO_LINGER = 0` (`RST`). A socket that the upstream closed first, and an idle socket at its `25 s` limit, close normally. Treat `ECONNRESET` at a request boundary or in a cancelled stream write as a normal disconnect.
