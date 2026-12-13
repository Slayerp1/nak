# 4. Networking, Keys, and `nakd`

A local `.nak` file opened from disk has no network origin, so network calls fail with `NetError::Transport(TransportError::NoNetworkOrigin)`. Serving `.nak` apps through `nakd` gives each app an authenticated `nak://` origin over QUIC with TLS 1.3 over TCP fallback.

## `nak_sdk::net`: `Query`, `Action`, and `Stream`

Store network handles (`Query`, `Action`, `Stream`) inside `App` so responses persist across frames (up to 256 active handles, with `Query` and `Action` defaulting to a 32 KiB heap buffer and `Stream` to 64 KiB, so apps keeping many handles raise `heap_size`).

Inside `render()`, drive network handles in this order before emitting UI:

1. Sync local user input (`frame.clicked_id()`, `frame.sync_text(...)`, `frame.events()`).
2. Call `query.fetch(ui, path)` (or `query.fetch_swr(ui, req)`) and read `data()`, `is_loading()`, `error()`, and `error_body()`.
3. Call `stream.open(ui, path)` and drain incoming frames in a `while let Some(msg) = stream.next_message(ui)` (or `next_chunk(ui)`) loop, then check `stream.is_ended()` to schedule reconnects.
4. Poll `action.take_completed()` and send new mutations with `action.send(ui, req("/save").content_type(CONTENT_BYTES), body)` (or `CONTENT_UTF8`, `CONTENT_POD`, `CONTENT_POSTCARD`, `CONTENT_JSON`, or an app-defined tag `>= 256`).
5. Emit the UI tree from the updated `App` state.

Key behaviors:

- **State vs event:** `Query` keeps its last `Ok` `Payload` readable via `data()` on every frame while the request stays unchanged under `fetch` (and across request changes under `fetch_swr`). `Action::take_completed()` and `Stream::next_message()` yield each completion or message once.
- **Anti-flicker hold (`FRAME_OUTPUT_HOLD`):** While `Query::fetch` has no `Ok` data yet, it holds the previous view for up to `clamp(rtt + 40 ms, 100 ms, 250 ms)` so fast replies swap cleanly without flashing a loading spinner. Use `fetch_swr` for live search or filter boxes so previous results stay interactive while updated queries load.
- **Opening-route prefetch:** Set `prefetch_route = true` in `nak_main!` so `nakd` runs a parallel `QUERY` for the app's opening route and streams the reply right behind the `.nak` image. Consume it by calling `query.fetch(ui, frame.route())` (or `fetch_swr`) on frame 0 without metadata or body.
- **Origin pictures:** Call `ui.image_path(style, "/photos/1.webp")` to fetch PNG, JPEG, or WebP files over `QUERY`. For private pictures, have an authenticated `Query` return a signed path and pass that to `ui.image_path`.
- **Data files:** `stream.open(ui, "/maps/world.bin")` reads a file of the folder `nakd` serves, one `next_chunk` at a time. It takes files up to 512 MiB, past the 16 MiB of a `Query`.
- **Error formatting:** Call `error.as_str()` on `NetError` or `TransportError` for a static UI label without pulling `core::fmt::Debug` into `.nak`. Every handle also exposes `is_degraded()` when the connection fell back from QUIC to TCP.

## Links and Routes

- `ui.link_to(ID, label, target)` (and `ui.style_link_to`) writes a Host-followed link. `/path`, `?query`, and `#fragment` navigate within the running app, `nak:/slug/path` opens another app on the same server, `nak://host/path` opens another server, and `https://` or `mailto:` opens in the OS default handler.
- Call `nak_sdk::navigate(target)` or `nak_sdk::replace_route(target)` for programmatic navigation.
- Read the app's route (the path after `/<slug>`) with `frame.route()`, `frame.route_path()`, `frame.route_fragment()`, and `frame.query_params()` (plus `decode_percent`). Check `frame.is_first_frame() || frame.is_route_changed()` to sync `App` state from the route.
- `#name` fragments automatically scroll to `id("name")` (and `#name-42` matches `item_id("name", 42)`).

## Publisher Keys, TOFU Pinning, Rotation, and Delegation

Your Ed25519 publisher key is your permanent identity in NAK. Clients pin the publisher public key on first visit (Trust On First Use) for every public host and check every future `.nak` signature and server delegation against it.

- **Keep the publisher key offline:** Losing or replacing your publisher key breaks every user who already pinned your domain (recovery keys are planned after v0.1).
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

`nakd` serves `.nak` apps and static files from a folder (`index.nak` is the root app and `<slug>.nak` is served at `/<slug>`). For local development:

```bash
nakd --key dev.key ./site
```

`--key` signs an in-memory delegation for local or LAN testing and prints the `nak://127.0.0.1:9000/...` address with `?nak-key=`. Restart `nakd` after repacking an app, since it preloads `.nak` files at startup.

For server-side backends and production setup, see [`nakd/README.md`](../nakd/README.md):

- [Embedded Rust server (`nakd::Router`)](../nakd/README.md#1-embedded-rust-server-nakdrouter)
- [Reverse-proxy backends (`--upstream`, `--static`, and `nakd::run_backend`)](../nakd/README.md#2-upstream-backend-protocol---upstream-and---static)
- [Running and deploying `nakd` on a VPS](../nakd/README.md#6-running-and-deploying-nakd) (including the Windows Firewall `--bind` note)

## Sharing `nak://` Links on the Web

Most web platforms (GitHub, Reddit, Hacker News, X, Discord, messaging apps) do not make custom URI schemes like `nak://` clickable, and readers without `nak` installed cannot open them directly. Anyone hosting a `nak://` server can share clickable HTTPS links using the stateless launcher at `open.nak-labs.org`:

```text
https://open.nak-labs.org/<your-host>/<app>
```

The page runs entirely in the browser, does not proxy or host your app, hands `nak://<your-host>/<app>` over to the local `nak` client, and shows a download link if `nak` is not installed yet.

---

**Companion examples:** [`guests-fullstack/studio`](../guests-fullstack/studio/README.md), [`guests-fullstack/gallery`](../guests-fullstack/gallery/README.md) · **Next:** [5. C and Other Languages](05-c-and-other-languages.md)
