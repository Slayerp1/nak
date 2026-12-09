# The `nak` URI Scheme

**Status:** Provisional specification (`v0.1`, targeting RFC 7595 registration)

The `nak` URI scheme identifies signed `.nak` applications and application routes served over the `nak/1` protocol (QUIC and TLS 1.3 over TCP with ALPN `nak/1`).

## Syntax

This specification uses ABNF (RFC 5234) and references rules from RFC 3986. Scheme matching is ASCII case-insensitive and canonicalizes to lowercase `nak`.

```abnf
nak-URI       = "nak://" authority [ path-abempty ] [ "?" query ] [ "#" fragment ]

authority     = host [ ":" port ]
host          = IP-literal / IPv4address / reg-name
IP-literal    = "[" IPv6address "]"
port          = nonzero-port       ; 1..65535 (decimal), default 443 when omitted
nonzero-port  = 1*5DIGIT           ; parsed as unsigned 1..65535

path-abempty  = *( "/" segment )   ; defaults to "/" when omitted
```

A relative in-server form `nak:/path[?query][#fragment]` (single slash, no authority) is accepted inside guest link targets to reference another app on the current server origin and resolves to `nak://<current-authority>/path[?query][#fragment]`.

The parser splits at the first `#` for `fragment` (allowing a second `#` inside `fragment`) and then at the first `?` before it for `query`. `path`, `query`, and `fragment` accept UTF-8 outside the forbidden character set below, rather than restricting strictly to RFC 3986 ASCII `pchar`.

### Host, Port, and Encoding Rules

- **No userinfo:** `userinfo@` is forbidden in `authority`.
- **DNS names (`reg-name`):** Lowercase ASCII DNS labels (RFC 1035, up to 253 bytes). A single trailing dot is stripped during normalization. Non-ASCII hosts are rejected and must be encoded as Punycode (`xn--`).
- **IP literals:** IPv4 and bracketed IPv6 literals are allowed (IPv6 zone identifiers containing `%` are rejected). Rejected literal ranges: `0.0.0.0/8`, link-local `169.254.0.0/16`, `224.0.0.0/3` (multicast, reserved, and broadcast), IPv4-compatible `::/96` except `::1`, SIIT `::ffff:0:0:0/96`, link-local `fe80::/10`, multicast `ff00::/8`, and RFC 6052 `64:ff9b::/96` carrying an embedded IPv4 address in those rejected ranges. IPv4-mapped literals (`::ffff:0:0/96`) canonicalize to IPv4 and follow the IPv4 rules.
- **Port:** Decimal integer `1..=65535` (`0` is invalid). Omitting `:port` defaults to port `443`, and canonical formatting omits `:443`.
- **Path, query, and fragment limits:** The combined UTF-8 length of `path`, `?query` (after removing `nak-key`), and `#fragment` must not exceed `4096` bytes (`MAX_ROUTE_BYTES`). Whitespace, ASCII control characters, BiDi control characters, line/paragraph separators, private-use characters, and invisible formatting characters are forbidden.
- **Path normalization and safety:** Empty path segments (`//`), dot segments (`.` or `..`, including percent-encoded `%2e` in either case), backslashes (`\`), and percent-encoded path separators (`%2f`, `%5c`) are rejected rather than collapsed.
- **Percent-encoding:** Query values and dynamic path segments percent-encode bytes outside RFC 3986 unreserved characters (`A-Za-z0-9-._~`) as uppercase `%XX`.

## App Slug, Route, and Fragment Semantics

- The first path segment selects an app `<slug>.nak` on the server when present. Otherwise, if `index.nak` exists it receives the full path. When no `index.nak` exists, the exact path `/` returns the server catalog and any other unknown path returns `NotFound`.
- Everything after `/<slug>` (starting with `/`) forms the in-app route passed to the guest.
- `#fragment` is never sent on the wire. Clients keep it locally, expose it to the guest in `frame.route_fragment()`, and scroll to the matching element ID on load or route change.

## The `nak-key` Query Parameter

A `nak://` URI may carry at most one `nak-key=<64-hex-digits>` query parameter encoding the 32-byte Ed25519 publisher public key (case-insensitive hex, canonicalized to lowercase).

- Clients strip `nak-key` from the query before sending the route on the wire and before exposing `route` to the guest (omitting `?` if no other parameters remain).
- Duplicate `nak-key` parameters, missing values, or malformed hex keys are rejected.
- On connection, the client verifies that the server's delegation certificate and `.nak` image chain back to the specified publisher key.

## Security Considerations

- **No silent path traversal:** Rejecting `.`, `..` (including `%2e` dot segments), `//`, `\`, `%2f`, and `%5c` prevents slug confusion and prefix escapes between `nakd` and upstream backends.
- **DNS rebinding protection:** For DNS names other than `localhost`, clients discard resolved private, loopback, link-local, documentation, and reserved IP addresses (including RFC 6052 NAT64-embedded private IPv4 addresses) and fail if no globally reachable address remains. `localhost` must resolve strictly to loopback addresses.
- **TOFU pinning and `nak-key`:** Public hosts pin their publisher key on first verified visit, protecting subsequent visits against DNS or BGP hijacking even when `nak-key` is omitted.
- **No credential leakage:** Forbidding `userinfo@` and stripping `nak-key` and `#fragment` before network transmission prevents credentials and fragment state from leaking to servers.
