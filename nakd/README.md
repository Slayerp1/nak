# `nakd`

`nakd` serves signed `.nak` apps and static files over `nak://` using QUIC and TLS 1.3 over TCP. Run `nakd` standalone as a reverse proxy of `nak/1` with `--upstream` for app backends over TCP or Unix sockets (including Rust backends served with `nakd::run_backend`), or embed `nakd::run` inside a Rust binary with `nakd::Router`.

Generate local API documentation for `nakd` from the repository root:

```bash
cargo doc --no-deps -p nakd --open
```

## 1. Embedded Rust Server (`nakd::Router`)

`nakd` is not published to crates.io yet while `nak-transport` tracks an unreleased `quinn-proto` patch, so depend on it as a git dependency from a standard Rust binary crate:

```toml
[dependencies]
nakd = { git = "https://github.com/nak-labs/nak", tag = "v0.1.0" }
```

Register `.query`, `.action`, and `.stream` routes on `Router` and pass it to `nakd::run` (or configure startup programmatically with `ServeOptions`, `Site::prepare`, and `Server::start`):

```rust
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use nakd::{AppError, CONTENT_UTF8, Reply, Request, Router, StreamWriter};

fn main() -> ExitCode {
    let subscribers: Arc<Mutex<Vec<StreamWriter>>> = Arc::default();
    let subs = Arc::clone(&subscribers);

    let notes = Router::new()
        .query("/items/:id", |req: &Request| {
            let id = req.param("id").unwrap_or_default();
            Ok(Reply::text(format!("item {id}")).with_code(200))
        })
        .action("/items", |req: &Request| {
            if req.body().is_empty() {
                return Err(AppError::new(400).with_body(CONTENT_UTF8, "empty item"));
            }
            Ok(Reply::bytes(req.body().clone()))
        })
        .stream("/events", CONTENT_UTF8, move |_req, writer: StreamWriter| {
            let _ = writer.try_send_message("ready");
            // Keep the writer alive to push later from any thread (dropping it sends FIN).
            subs.lock().unwrap().push(writer);
            Ok(())
        });

    let router = Router::new().app("notes", notes).router_workers(4);
    nakd::run(std::env::args_os(), router)
}
```

* **Mounting and fallthrough:** Top-level `Router` routes serve `index.nak` or a single `.nak` target. Calling `.app("notes", sub)` on the top `Router` mounts routes for `notes.nak`. Paths in an app's signed asset index (`--assets`) answer `QUERY` and `STREAM` from its files ahead of `Router`. Other unmatched `QUERY` and `STREAM` calls fall through to static files in the folder or one-file `.nak`. A `STREAM` of a file sends chunks as `Stream::next_chunk` reads them, while unmatched `ACTION` calls answer `NotFound`. A `.query` route can answer unindexed `ui.image_path` calls up to `16 MiB`. Static files and upstreams serve up to `512 MiB`, and `nak` accepts up to `128 MiB` per picture.
* **Route patterns and `Request`:** Patterns support static segments, named `:param` segments, and a trailing `/*rest` segment. Matching ranks static segments over named ones over `*rest`, with ties going to the route added first. Handlers inspect `Request` via `path()`, `param(name)`, `query_param(name)`, `peer_ip()`, `find_meta(key)`, `body()`, `content_type()`, and `is_0rtt()`, and answer with `Reply::text`, `Reply::bytes`, `Reply::new`, `Reply::with_code`, or `Reply::retry_1rtt()`. Call `.router_workers(n)` on the top `Router` to override the default router thread count (`available_parallelism` clamped to `2..=16`).
* **Streams:** `StreamWriter` is `Send + Sync`, so a shared hub can store writers and push from any thread with `try_send_message` (for `Stream::next_message`) or `try_send_chunk` (for `Stream::next_chunk`). Dropping a `StreamWriter` finishes the stream with `FIN` once queued bytes drain. `SendError::Full` means the per-stream `512 KiB` queue is full, `SendError::Busy` means server memory is at its cap, `SendError::Oversized` means the item exceeds `512 KiB` (including the 4-byte length prefix for messages), and `SendError::Closed` (or `writer.is_closed()`) means the client disconnected or cancelled the stream.

Run your binary with the flags of `nakd`, such as `--key dev.key <dir>` (or `--key dev.key app.nak`).

## 2. Upstream Backend Protocol (`--upstream` and `--static`)

With `--upstream`, `nakd` works as a reverse proxy of `nak/1`, terminating QUIC and TLS 1.3 and forwarding requests to app backends over TCP or Unix stream sockets using little-endian `nak/1` framing. Upstream sockets run without TLS and omit the 8-byte TCP multiplexer header, so keep them on loopback or a private network. Any language with sockets and binary struct packing can serve `Query`, `Action`, `Stream`, and `ui.image_path`.

Pass `--upstream <spec>` to `nakd` (at most one upstream per app, separate from `Router` on that app). Paths in an app's signed asset index (`--assets`) answer `QUERY` and `STREAM` from its files ahead of `--upstream`.

* `<addr>` forwards unindexed requests and `ACTION` calls of the root app (`index.nak` or a single `.nak` file).
* `/prefix=<addr>` forwards unindexed root requests and `ACTION` calls under `/prefix`, serving other `QUERY` and `STREAM` paths from `<dir>`.
* `<slug>=<addr>` forwards unindexed requests and `ACTION` calls of `<slug>.nak`, closing `<dir>/<slug>` to unindexed reads and other apps.
* `<slug>:/prefix=<addr>` forwards unindexed `<slug>.nak` requests and `ACTION` calls under `/prefix`, serving other `QUERY` and `STREAM` paths from `<dir>/<slug>/`.

For unindexed static folders behind `<addr>` or `<slug>=<addr>`, add repeatable `--static [slug:]/prefix` flags.

* `--static /assets` alongside `--upstream <addr>` serves `/assets/...` on `index.nak` straight from `<dir>/assets/`.
* `--static gallery:/photos` alongside `--upstream gallery=<addr>` serves `/photos/...` on `gallery.nak` from `<dir>/gallery/photos/`.

Each `--static` prefix applies four rules.

* `QUERY` and `STREAM` calls read files inside the folder of the prefix, and `ACTION` calls answer `NotFound`.
* A path that leaves that folder through `..` or a link answers `NotFound`.
* Requests of other apps still find `<dir>/<slug>` closed, the folder of the prefix included.
* Opening a route under `--static` skips `prefetch_route` behind the app image.

Startup fails when `--static` names an app without an unprefixed `--upstream`, or when two prefixes of one app overlap. Startup also refuses `--static` on a one-file `.nak`, whose indexed assets already answer ahead of `--upstream`. Adding `--static` there would block unindexed routes under that prefix from reaching the upstream.

`<addr>` is an IP literal with a non-zero port (`127.0.0.1:9001` or `[::1]:9001`) or `unix:/absolute/path` on Unix. `nakd` does not resolve host names and refuses unspecified (`0.0.0.0`, `::`), multicast, and broadcast addresses.

The client sends the slug apart from the route, so the upstream receives the route without `/<slug>`. Opening `nak://host/gallery/album?tag=cats` on `gallery.nak` sends `/album?tag=cats` to the upstream. With `prefetch_route = true`, `nakd` prefetches the opening route over `QUERY` from a matching `--upstream` or `Router` `.query`. That `QUERY` sends empty client metadata and `body_len = 0`, while `--upstream` still receives the gateway pairs (`nak-client-ip`, plus `nak-early-data` on a 0-RTT load). Opening routes listed in the app's signed asset index or under `--static` skip prefetching.

### Serving a Rust `Router` as a Backend (`nakd::run_backend`)

To keep standalone `nakd` on port `443` while isolating each Rust app in its own process, serve a `nakd::Router` as a backend behind `--upstream` with `nakd::run_backend` (or programmatically with `BackendOptions` and `Server::start_backend`).

```rust
use std::process::ExitCode;
use nakd::{Reply, Request, Router};

fn main() -> ExitCode {
    let router = Router::new().query("/items/:id", |req: &Request| {
        let id = req.param("id").unwrap_or_default();
        Ok(Reply::text(format!("item {id} for {}", req.peer_ip())))
    });
    nakd::run_backend(std::env::args_os(), router)
}
```

Run the backend on a loopback TCP address or Unix socket and point standalone `nakd` at it.

```bash
my-backend --listen 127.0.0.1:9001
nakd --key dev.key --upstream notes=127.0.0.1:9001 <dir>
```

* **Same handler contract.** `Router`, `Request`, `Reply`, `AppError`, and `StreamWriter` work the same as in embedded mode. `Request::peer_ip()` reads `nak-client-ip`, `Request::is_0rtt()` reads `nak-early-data`, gateway `nak-*` pairs are stripped from `Request::meta()` and `Request::find_meta()`, and unmatched routes answer `NotFound`.
* **Top-level routes only.** Because `nakd` strips the app slug before forwarding, `run_backend` and `Server::start_backend` require at least one route on the top `Router` and reject `.app(...)` mounts.
* **Loopback and Unix sockets only.** `--listen <addr>` accepts `127.0.0.1:<port>`, `[::1]:<port>` (including port `0` for an OS-assigned port), or `unix:/absolute/path` on Unix, and refuses non-loopback addresses so remote hosts cannot spoof `nak-client-ip`. On Unix, a stale socket file whose connect returns `ConnectionRefused` is removed before binding.
* **Limits and socket reuse.** `--max-memory <MiB>` bounds the buffers with the request windows, which take one eighth of it. `--max-connections <N>` bounds the gateway sockets (clamped to the open-file limit). `--max-memory-per-ip <MiB>` bounds the memory of one `nak-client-ip` and defaults to one eighth of `--max-memory`. It requires at least `17 MiB` (or `--max-memory` when smaller), and gateway sockets skip the per-IP connection cap. One client address can use all free router threads, with contended threads shared fairly across addresses. Pooled sockets are reused across sequential unary replies and closed cleanly when a stream ends.

## 3. Request Layout (`nakd` to Upstream)

Each request starts with a 16-byte little-endian `RequestHeader` (Python `struct` format `"<BBHHHHHI"`):

| Byte range | Field | Type | Value on upstream hop |
| :--- | :--- | :--- | :--- |
| `0..1` | `wire_version` | `u8` | `1` (`NAK1_WIRE_VERSION`) |
| `1..2` | `wire_op` | `u8` | `4` = `WIRE_OP_QUERY`, `5` = `WIRE_OP_ACTION`, `6` = `WIRE_OP_STREAM` |
| `2..4` | `flags` | `u16` | `0` |
| `4..6` | `content_type` | `u16` | The content type the client sent, a `CONTENT_*` of NAK in `0..=255` (`0` Bytes, `1` Utf8, `2` Pod, `3` Postcard, `4` Json) or an app-defined tag in `256..=65535` |
| `6..8` | `slug_len` | `u16` | `0` (stripped before forwarding) |
| `8..10` | `path_len` | `u16` | `1..=4096` |
| `10..12` | `meta_len` | `u16` | `0..=4352` (`MAX_UPSTREAM_META_BYTES`) |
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
| `2..4` | `content_type` | `u16` | `0` = Bytes, `1` = Utf8, `2` = Pod, `3` = Postcard, `4` = Json (`0..=255` reserved for NAK, `256..=65535` for app-defined tags, must be `0` on `2` and `3`) |
| `4..8` | `code` | `u32` | App status code on `0` and `1`, nonzero server `TRANSPORT_ERR_*` code on `2`, or `0` on `3` |
| `8..12` | `body_len_hint` | `u32` | Exact body byte length, or `0xFFFF_FFFF` when streaming or unknown upfront |

### Outcomes and Error Codes

* `OUTCOME_OK` (`0`) delivers the body, `content_type`, and `code` to `Query`, `Action`, `Stream`, or `ui.image_path`.
* `OUTCOME_APP_ERROR` (`1`) surfaces `NetError::App(code)` and delivers the error body to `Query::fetch`, `Action`, or `Stream`. Under `Query::fetch_swr`, the client drops the error body so stale `Ok` data remains intact.
* `OUTCOME_GATEWAY_ERROR` (`2`) reports an infrastructure or rate-limit failure using a server `TRANSPORT_ERR_*` `code`:
  * Input and quota codes are `1` `InvalidArg`, `2` `TooManyOps`, `7` `Oversized`, `11` `RateLimited`, and `15` `RequestTooLarge`.
  * Wire codes are `3` `Busy`, `5` `ConnectFailed`, `6` `Timeout`, `8` `ResetOrTruncated`, `9` `NotFound`, `10` `UpstreamUnavailable`, and `12` `ProtocolError`.
  * Clients retry `QUERY` on `3` (`Busy`), while `nakd` rewrites `3` on `ACTION` to `10` (`UpstreamUnavailable`).
  * Client-local codes (`4`, `13`, `14`, `16`) are invalid from an upstream and fail with `ProtocolError`.
* `OUTCOME_RETRY_1RTT` (`3`) requires `content_type == 0`, `code == 0`, `body_len_hint == 0`, and `nak-early-data == "1"`, asking the client to resend over 1-RTT.

### Body Length, Limits, and Streaming

* Finite unary replies (`body_len_hint < 0xFFFF_FFFF`) write exact `body_len_hint` bytes after the header. `nakd` caps unary responses at `512 MiB`. The `nak` client accepts up to `128 MiB` for `ui.image_path` and `16 MiB` for guest `Query` and `Action` buffers. Writing past `body_len_hint` closes the socket and records an upstream failure.
* Unknown-length unary replies (`body_len_hint == 0xFFFF_FFFF`) write up to `512 MiB` and close the write half (EOF) to finish. Prefer a finite `body_len_hint` on `QUERY` to keep the socket pooled and let `Query` auto-resize past `32 KiB`.
* Server-pushed streams (`WIRE_OP_STREAM` with `OUTCOME_OK` and `body_len_hint == 0xFFFF_FFFF`) lift the `512 MiB` cap and `60 s` timer:
  * Write raw payload batches for `Stream::next_chunk`.
  * Prefix each message with its 4-byte little-endian length (`struct.pack("<I", len(message)) + message`) for `Stream::next_message`.
  * Close the socket write half (EOF) to end the stream cleanly.
  * Backpressure flows from the client through `nakd` to the upstream socket, so a stalled viewer stops draining its TCP connection. Fan-out backends should avoid holding a shared lock across blocking socket writes and should set a write timeout or drop slow subscribers.

## 5. Connection Reuse, Timeouts, and Socket Close Rules

* `nakd` dials within `5 s` and applies a `60 s` progress timeout to unary calls and stream headers.
* `WIRE_OP_QUERY` reuses idle pooled sockets for up to `25 s` and redials once on stale EOF.
* `--max-upstream-sockets` bounds the upstream sockets open at once.
* `WIRE_OP_ACTION` and `WIRE_OP_STREAM` open fresh sockets, and exact-length `ACTION` sockets join the `QUERY` pool afterward.
* Read all `body_len` request bytes before reading the next `RequestHeader` on a pooled socket.
* Loop reading requests until EOF on sockets whose responses used a finite `body_len_hint`.
* Before rejecting a large `ACTION` early, drain `body_len` bytes or call `shutdown(SHUT_WR)` and read until EOF. Closing with unread bytes in the OS receive buffer sends a TCP `RST` that drops your response.
* `nakd` closes a cancelled or evicted TCP socket with `SO_LINGER = 0` (`RST`). A socket that the upstream closed first, and an idle socket at its `25 s` limit, close normally. Treat `ECONNRESET` at a request boundary or in a cancelled stream write as a normal disconnect.

### Minimal Python 3 Upstream Example

```python
import socket, struct, threading

def recv_exact(conn, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)

def serve_conn(conn):
    with conn:
        try:
            while (hdr := recv_exact(conn, 16)) is not None:
                _ver, op, _flags, _ct, _slug, path_len, meta_len, body_len = struct.unpack("<BBHHHHHI", hdr)
                payload = recv_exact(conn, path_len + meta_len + body_len)
                if payload is None:
                    break
                path = payload[:path_len].decode("utf-8")
                if op == 4:  # WIRE_OP_QUERY
                    body = f"hello from {path}".encode("utf-8")
                    conn.sendall(struct.pack("<BBHII", 0, 0, 1, 0, len(body)) + body)
                else:
                    conn.sendall(struct.pack("<BBHII", 2, 0, 0, 9, 0))  # GATEWAY_ERROR, NotFound
        except (ConnectionResetError, BrokenPipeError):
            pass

srv = socket.create_server(("127.0.0.1", 9001), reuse_address=True)
while True:
    conn, _ = srv.accept()
    threading.Thread(target=serve_conn, args=(conn,), daemon=True).start()
```

## 6. Running and Deploying `nakd`

`nakd` serves `.nak` apps and static files from a folder (`index.nak` is the root app and `<slug>.nak` is served at `/<slug>`). When no `index.nak` is present, `/` returns the app catalog and any unknown path returns `NotFound`. It loads `.nak` files at startup and again on a reload.

### Local Development

```bash
nakd --key dev.key ./site
```

`--key` signs an in-memory delegation for local or LAN testing and prints the `nak://127.0.0.1:9000/...` address with `?nak-key=`.

**Windows Firewall note (`nakd --bind`):** The first time `nakd` binds a non-loopback address on Windows, Windows Defender Firewall shows an allow prompt. Clicking **Cancel** writes a persistent **Block** rule for that `nakd.exe` path, which silently drops remote QUIC and TCP traffic until you change or remove it under **Windows Security -> Firewall & network protection -> Allow an app through firewall**.

### Deploying on a VPS

1. Open **UDP 443** (QUIC) and **TCP 443** (TLS 1.3 fallback) on your VPS firewall and point your DNS `A`/`AAAA` records at the server IP.
2. Upload your packed `.nak` (and optional `.sym`) files into `/srv/nak/site/`. An app packed with `--assets` needs its `.nakidx` beside it, and `nakd` skips an app whose signed asset index is missing or of another build. Apps packed with `--one-file` carry their index and assets inside the `.nak` itself. Place `cert.der` (signed offline via `nak-pack delegate`) and the server-only `server.key` (`chmod 600`) in `/etc/nak/` outside the served folder (`nakd` refuses to start if `--server-key` sits inside the served directory).
3. Start any `--upstream` backends on loopback (`127.0.0.1:<port>` or `unix:/run/nak/<app>.sock`), then run `nakd` on port 443 (grant `AmbientCapabilities=CAP_NET_BIND_SERVICE` in systemd so `nakd` runs as an unprivileged user):

```bash
nakd --bind 0.0.0.0 --bind :: --port 443 \
  --delegation /etc/nak/cert.der --server-key /etc/nak/server.key \
  --upstream studio=127.0.0.1:9602 \
  /srv/nak/site
```

4. Add `ExecReload=/bin/kill -HUP $MAINPID` to the systemd unit so `systemctl reload nakd` serves updated `.nak` files without a restart.
5. Share `nak://example.com` (or `nak://example.com?nak-key=<publisher-pubkey-hex>` for first-visit verification).

### Reloading Apps

A reload serves updated `.nak` files without closing open connections. In-flight downloads and streams finish with the bytes they started with, and running apps keep their current build until their next load.

| Where `nakd` runs | How to reload |
| :--- | :--- |
| In a terminal | Press Enter |
| Without a terminal on Linux or macOS (systemd, a container without `-t`) | Send `SIGHUP` |
| Embedded in a Rust server | Call `Server::reload_catalog` |

* `nakd` prints the result, such as `Reloaded 6 apps, 1 changed`. `systemctl reload` returns before that line appears, so check it with `journalctl -u nakd`.
* If a served app's new file fails to load, the whole reload is refused and `nakd` keeps serving the previous catalog. Deleting a file removes its app unless a `Router` mount or `--upstream` requires it.
* Replace a served file with a rename (`rsync`, or `mv` from a temporary file beside it). Overwriting a one-file app in place corrupts assets that the old version may still be serving.
* Copy a new `.nakidx` and `.sym` alongside their `.nak`. An app that signs an asset index refuses to load without a matching `.nakidx`.
* Other files in the folder are read on each request and update without a reload. An app packed with `--assets` refuses a modified asset until reloaded, so reload right after copying.
* A new delegation, key, or flag still requires a restart. Both the old and new catalogs sit in memory briefly during a reload.

### Status and Stop

A running `nakd` prints a single-line status snapshot on demand.

```text
2026-12-21T13:43:10Z [nakd] up 3d 4h, 6 apps, 41 QUIC and 3 TCP connections of 4096, memory 12 of 448 MiB, 2 of 16 router jobs, 5 of 1024 open files, 0 of 4096 upstream sockets, 18231 requests, 412 MiB sent, waiting: reply_read=2
```

| Where `nakd` runs | Status line | Stop |
| :--- | :--- | :--- |
| In a terminal | Press `s` and Enter | Press `Ctrl+C` |
| Under systemd | `systemctl kill -s SIGUSR1 nakd` | `systemctl stop nakd` |
| Without a terminal on Linux or macOS | Send `SIGUSR1` | Send `SIGTERM` |

* Requests and sent bytes count from startup. `waiting` appears only while a limit makes operations wait.
* `SIGUSR1` terminates `nakd` v0.2.0 and older, and any `nakd` whose stdin is a terminal. Upgrade the binary before a script sends it.
* Without a terminal, `SIGTERM` prints the pending summary, closes open connections without draining in-flight requests, and returns `ExitCode::SUCCESS` from `nakd::run` so a `Router` binary can finish `main`.
* If a blocking `Router` handler does not finish within 5 seconds of `SIGTERM`, `nakd` prints the pending summary and exits with code 0. A second `SIGTERM` terminates the process immediately, except as PID 1 of a container.

### Log Lines

`nakd` and an embedded `Server` write runtime logs to stdout. Startup errors go to stderr.

```text
2026-12-21T13:37:03Z [nakd] Serving 2 apps on port 443 in production mode
2026-12-21T13:41:19Z [nakd] warning: static file /report.pdf of the app 'notes' failed 1 time, last: Permission denied (os error 13)
2026-12-21T13:42:19Z [nakd] warning: QUERY /items/:id of the app 'notes' failed 3 times in last 60s, last: panicked, index out of bounds at src/main.rs:41
```

* Each line starts with a UTC timestamp, or with a journal priority prefix under systemd so `journalctl -u nakd -p warning` filters warnings directly.
* The first summary prints immediately, and subsequent events roll up into one summary per minute.
* Each failing route, static file, folder without permission, and upstream gets its own warning line with a count and the latest error. A minute prints up to eight lines per kind of failure, and the rest is counted in one line such as `4 other failures in last 60s`.
* Static file requests warn when a file or folder lacks permission, fails to open or read, or shrinks while being served. Requests for missing files or directories stay silent.
* The `rejected` summary names up to three proven client addresses responsible for at least one eighth of rejections (as in `top: 203.0.113.7 (48)`, with IPv6 grouped by `/56`). Unproven peers, `max_connections`, and `per_ip_memory` count without an address.
* A background writer owns stdout so the server keeps serving when stdout is closed, full, or failing. Up to `1 MiB` of output is buffered for a slow reader, and the warning `dropped N lines` marks any gap.

### Request Lines

`--log-requests` (or `ServeOptions::log_requests`) prints one line per request. It is off by default, since client addresses and paths can be personal data. Limit how long the lines are kept, for example with `MaxRetentionSec=` in `journald.conf`.

```text
2026-12-21T13:44:02Z [nakd] request ip=203.0.113.7 via=quic early=no op=QUERY app=studio result=ok bytes=1840 recv_ms=0 first_ms=12 total_ms=80 path=/api/items
```

| Field | Meaning |
| :--- | :--- |
| `early` | `yes` for a request in 0-RTT, whose `ip` is not proven |
| `app` | App slug, or `/` for the root app |
| `bytes` | Reply body bytes handed to the connection |
| `recv_ms` | Time until the request body arrived |
| `first_ms` | Time from there to the first byte of the reply |
| `total_ms` | Time until the client acknowledged the reply over QUIC, or until the connection took it over TCP |
| `path` | Path without its query, cut after 256 bytes |

A field without a value prints `-`.

| Result | Meaning |
| :--- | :--- |
| `ok` | The whole reply left |
| `app_error:<code>`, `retry_1rtt` | Answer of the handler or the upstream |
| `not_found`, `busy`, `timeout`, ... | Name of the `TRANSPORT_ERR_*` code of the reply, or `error:<code>` for a code without a name |
| `file_error` | `nakd` could not read the file, and a warning holds the reason |
| `upstream_lost` | The upstream failed after its response head |
| `too_slow` | `nakd` reset a reply that the client took too slowly |
| `cancelled` | The client stopped the request |
| `lost` | The connection closed first |

* The server prints at most 200 request lines per second and keeps the last 50 for results other than `ok`. The summary counts the rest, as in `left out 812 request lines in last 60s`. One client can use up the lines of a second.
* An `OPEN_APP` that carries the first reply of its route prints one line, with the bytes of both and the result of the route.
