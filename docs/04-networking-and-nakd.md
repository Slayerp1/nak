# 4. Networking, Keys, and `nakd`

A bare local `.nak` file lacks an origin, so requests return `NetError::Transport(TransportError::NoNetworkOrigin)`. Opening a folder (`nak ./site`) or a one-file app (`nak ./site.nak`) serves static assets directly from disk. Serving apps through `nakd` provides an authenticated `nak://` origin over QUIC with TLS 1.3 over TCP fallback.

## `nak_sdk::net`: `Query`, `Action`, and `Stream`

Store network handles (`Query`, `Action`, `Stream`) inside `App` so responses persist across frames (up to 256 active handles, with `Query` and `Action` defaulting to a 32 KiB heap buffer and `Stream` to 64 KiB, so apps keeping many handles raise `heap_size`).

Inside `render()`, drive network handles in this order before emitting UI:

1. Sync local user input (`frame.clicked_id()`, `frame.sync_text(...)`, `frame.events()`).
2. Call `query.fetch(ui, path)` (or `query.fetch_swr(ui, req)`, with a path such as `"/items"` or `("/items/", id)`) and read `data()`, `is_loading()`, `error()`, and `error_body()`.
3. Call `stream.open(ui, path)` and drain incoming frames in a `while let Some(msg) = stream.next_message(ui)` (or `next_chunk(ui)`) loop, then check `stream.is_ended()` to schedule reconnects.
4. Poll `action.take_completed()` and send new mutations with `action.send(ui, req("/save").content_type(CONTENT_BYTES), body)` (or `CONTENT_UTF8`, `CONTENT_POD`, `CONTENT_POSTCARD`, `CONTENT_JSON`, or an app-defined tag `>= 256`).
5. Emit the UI tree from the updated `App` state.

Key behaviors:

- **State vs event:** `Query` keeps its last `Ok` `Payload` readable via `data()` on every frame while the request stays unchanged under `fetch` (and across request changes under `fetch_swr`). `Action::take_completed()` and `Stream::next_message()` yield each completion or message once.
- **Parsed replies:** check `query.take_changed()` before parsing `query.data()` into `App`. It returns `true` once after new data arrives or held data is cleared, including when a reply arrived while the tab was hidden.
- **Anti-flicker hold (`FRAME_OUTPUT_HOLD`):** While `Query::fetch` has no `Ok` data yet, it holds the previous view for up to `clamp(rtt + 40 ms, 100 ms, 250 ms)` so fast replies swap cleanly without flashing a loading spinner. Use `fetch_swr` for live search or filter boxes so previous results stay interactive while updated queries load.
- **Opening-route prefetch:** Set `prefetch_route = true` in `nak_main!` so `nakd` runs a parallel `QUERY` for the app's opening route and streams the reply right behind the `.nak` image. Consume it by calling `query.fetch(ui, frame.route())` (or `fetch_swr`) on frame 0 without metadata or body.
- **Origin images:** Call `ui.image_path(style, "/photos/1.webp", alt)` to fetch PNG, JPEG, or WebP images over `QUERY`. Packing with `--assets` gives static images their size upfront and checks their SHA-256 hash before decode. A modified file draws the broken image. For private images, return a signed path from an authenticated `Query` and pass it to `ui.image_path`.
- **Data files:** Fetch static files up to 16 MiB with `Query`. Stream larger files up to 512 MiB chunk by chunk with `stream.open(ui, "/maps/world.bin")` and `next_chunk`. With `--assets`, a file that differs from its signed hash fails with `TransportError::Integrity`.
- **Error formatting:** Call `error.as_str()` on `NetError` or `TransportError` for a static UI label without pulling `core::fmt::Debug` into `.nak`. Every handle also exposes `is_degraded()` when the connection fell back from QUIC to TCP.

## Links and Routes

- `ui.link_to(ID, style, label, target)` writes a Host-followed link, and `ui.with_link(ID, style, target)` turns a card, row, or image style into a link. Targets accept any `TextSource`, such as `("?tag=", tag)`. `/path`, `?query`, and `#fragment` navigate within the running app, `nak:/slug/path` opens another app on the same server, `nak://host/path` opens another server, and `https://`, `http://` or `mailto:` opens in the OS default handler.
- Call `nak_sdk::navigate(target)` or `nak_sdk::replace_route(target)` for programmatic navigation using any `TextSource` target.
- Read the app's route (the path after `/<slug>`) with `frame.route()`, `frame.route_path()`, `frame.route_fragment()`, and `frame.query_params()` (plus `decode_percent`). Check `frame.is_first_frame() || frame.is_route_changed()` to sync `App` state from the route.
- `#name` fragments automatically scroll to `id("name")` (and `#name-42` matches `item_id("name", 42)`).

## Publisher Keys, TOFU Pinning, Rotation, and Delegation

Your Ed25519 publisher key is your permanent identity in NAK. Clients pin the publisher public key on first visit (Trust On First Use) for every public host and check every future `.nak` signature and server delegation against it.

- **Verify the first visit:** Share your link with `?nak-key=<publisher-pubkey-hex>`. The client then checks the server against that key on the first visit too. Without it, the first visit trusts the key that the server presents, the same trust on first use model as SSH. A link is only as trustworthy as the place it was found ([details](uri-scheme.md#key-pinning-and-hostile-nak-key-links)).
- **Keep the publisher key offline and backed up:** Keep the key and its backups away from the server. Key rotation (below) does not disturb users. If every copy is lost, a new key works for new visitors, but returning users see a warning page and continue only by choosing **Trust this key**. The page tells them to do that only after the publisher confirms the change through another channel. Offline recovery keys are on the [roadmap](../ROADMAP.md).
- **Rotate without breaking pins:** Run `nak-pack rotate --key old.key --out new.key` to generate a successor key carrying a signed key chain back to the original genesis key. `nak-pack pubkey new.key` continues to print the original genesis identity.
- **Delegate a domain key for production:** Never copy your offline publisher key onto a public VPS. Generate a separate server TLS key on the server, sign a delegation certificate offline with your publisher key, and pass both to `nakd`:

```bash
# On the server: generate a server TLS key and print its public key
nak-pack keygen server.key
nak-pack pubkey server.key

# Offline on your workstation: sign a delegation for your domain (1 to 8 --san entries)
nak-pack delegate --key publisher.key --server-pubkey <server-pubkey-hex> \
  --san example.com --days 365 --out cert.der
```

## Running and Extending `nakd`

`nakd` serves `.nak` apps and static files from a folder (`index.nak` at `/` and `<slug>.nak` at `/<slug>`). Pass `--assets <folder>` to `nak-pack pack` or `nak-pack build` to write `<name>.nakidx` and sign every asset hash. Add `--one-file` to pack the image, its index, and the asset folder into one self-contained `.nak` file.

```bash
# Index static assets beside the .nak, or pack everything into one .nak file
nak-pack build --key dev.key --assets ./site --out ./site/index.nak
nak-pack build --key dev.key --assets ./site --one-file --out ./site.nak

# Open a folder or one-file app from disk, or serve either over nak://
nak ./site
nak ./site.nak
nakd --key dev.key ./site
nakd --key dev.key ./site.nak
```

`--key` signs an in-memory delegation for local or LAN testing and prints the `nak://127.0.0.1:9000/...` link with `?nak-key=`. `nakd` skips an app whose signed `.nakidx` is missing or comes from another build. Indexed paths answer `QUERY` and `STREAM` directly from the app's files ahead of `--upstream` and `Router`. For unindexed static folders behind an unprefixed `--upstream`, pass `--static [slug:]/prefix`. After repacking an app, press Enter in `nakd`'s terminal to serve the new file, or press `s` and Enter to print a status line. Pass `--log-requests` to log [each request](../nakd/README.md#request-lines). On a server, see [Reloading Apps](../nakd/README.md#reloading-apps) and [Status and Stop](../nakd/README.md#status-and-stop).

See [`nakd/README.md`](../nakd/README.md) for server-side backends and production deployment.

- [Embedded Rust server (`nakd::Router`)](../nakd/README.md#1-embedded-rust-server-nakdrouter)
- [Reverse-proxy backends (`--upstream`, `--static`, and `nakd::run_backend`)](../nakd/README.md#2-upstream-backend-protocol---upstream-and---static)
- [Running and deploying `nakd` on a VPS](../nakd/README.md#6-running-and-deploying-nakd) (including the Windows Firewall `--bind` note)
- [Logs and warnings (`stdout` and `journalctl`)](../nakd/README.md#log-lines)

## Sharing `nak://` Links on the Web

Most web platforms (GitHub, Reddit, Hacker News, X, Discord, messaging apps) do not make custom URI schemes like `nak://` clickable, and readers without `nak` installed cannot open them directly. Anyone hosting a `nak://` server can share clickable HTTPS links using the stateless launcher at `open.nak-labs.org`:

```text
https://open.nak-labs.org/<your-host>/<app>
```

The page runs entirely in the browser, does not proxy or host your app, hands `nak://<your-host>/<app>` over to the local `nak` client, and shows a download link if `nak` is not installed yet.

---

**Companion examples:** [`guests-fullstack/studio`](../guests-fullstack/studio/README.md), [`guests-fullstack/gallery`](../guests-fullstack/gallery/README.md) · **Next:** [5. C and Other Languages](05-c-and-other-languages.md)
