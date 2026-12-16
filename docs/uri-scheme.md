# The `nak` URI Scheme

`nak` stands for Networked Application Kernel. A `nak` URI identifies a signed `.nak` application or route served over the `nak/1` protocol. The protocol runs over QUIC, with TLS 1.3 over TCP as the fallback. Both transports use the ALPN identifier `nak/1`.

| Field | Value |
| :--- | :--- |
| Version | 1 |
| Date | 2026-12-16 |
| Status | Provisional (RFC 7595) |
| Contact | Petros Papatheodorou `<naklabs.org@gmail.com>` |
| Change controller | NAK Labs (Petros Papatheodorou `<naklabs.org@gmail.com>`) |
| Registered version | `https://github.com/nak-labs/nak/blob/uri-scheme-1/docs/uri-scheme.md` |
| Latest version | `https://github.com/nak-labs/nak/blob/main/docs/uri-scheme.md` |

## Syntax

This specification uses ABNF and the core rules `ALPHA` and `DIGIT` of RFC 5234. The rules `IPv4address`, `IPv6address`, `pchar`, `query`, and `fragment` come from RFC 3986.

```abnf
nak-uri        = "nak://" nak-authority nak-path
                 [ "?" query ] [ "#" fragment ]

nak-authority  = nak-host [ ":" nak-port ]
nak-host       = nak-ip-literal / IPv4address / nak-dns-name
nak-ip-literal = "[" IPv6address "]"
nak-dns-name   = nak-label *( "." nak-label ) [ "." ]
nak-label      = ( ALPHA / DIGIT )
                 [ 0*61( ALPHA / DIGIT / "-" ) ( ALPHA / DIGIT ) ]
nak-port       = %x31-39 *4DIGIT
nak-path       = *( "/" *pchar )
```

The optional `nak-key` parameter is part of `query` and has its own section below.

Every `nak` URI has `"//"` followed by a non-empty `nak-authority`. Forms without an authority, such as `nak:/app` or `nak:app`, are invalid. The grammar accepts some strings that the rules below reject, such as port 99999.

Links inside a NAK application have separate target forms, which are outside this specification. The [NAK guide](04-networking-and-nakd.md) describes them.

## Scheme, Authority, Path, and Character Rules

### Scheme and Authority

Scheme matching is ASCII case-insensitive and normalizes to lowercase `nak`. The `userinfo@` subcomponent is forbidden. An empty host or an empty port is invalid.

### DNS Hostnames

A DNS name consists of ASCII letters, digits, and hyphens in labels of 1 to 63 bytes. Total length excluding any trailing dot is at most 253 bytes. Uppercase ASCII letters are accepted and converted to lowercase. A single trailing dot is stripped during normalization.

A DNS name whose final label contains only digits or begins with `0x` is rejected. Non-ASCII hostnames are rejected and must be written as A-labels (`xn--`, RFC 5890). The client does not decode or validate A-labels.

### IP Literals

IPv4 literals and bracketed IPv6 literals are allowed. IPv6 zone identifiers containing `%` are rejected. IPv4-mapped IPv6 literals (`::ffff:0:0/96`) convert to IPv4 and follow IPv4 rules.

Clients reject these IP literal ranges:

- IPv4 `0.0.0.0/8`, link-local `169.254.0.0/16`, and `224.0.0.0/3`
- IPv6 `::/96` except `::1`, SIIT `::ffff:0:0:0/96`, link-local `fe80::/10`, and multicast `ff00::/8`
- RFC 6052 `64:ff9b::/96` carrying an embedded IPv4 address in any rejected IPv4 range

### Port

A port is a decimal integer from 1 to 65535. Port 0 and values above 65535 are invalid. An omitted port defaults to 443. Canonical formatting omits `:443` and leading zeros. The NAK v0.1.0 parser also accepts leading zeros on input, such as `:00443`.

### Path, Query, and Fragment Limits

The parser splits at the first `#` to find `fragment`. It then splits the prefix at the first `?` to find `query`. An omitted path defaults to `/`. After removing `nak-key`, the combined UTF-8 length of `path`, `?query`, and `#fragment` is at most 4096 bytes.

### Forbidden Characters

The parser rejects these characters in `path`, `query`, and `fragment`:

- All Unicode whitespace characters
- ASCII controls (`U+0000` to `U+001F`, `U+007F`) and C1 controls (`U+0080` to `U+009F`)
- Private-use code points (`U+E000` to `U+F8FF`, `U+F0000` to `U+FFFFD`, `U+100000` to `U+10FFFD`)
- Line and paragraph separators (`U+2028`, `U+2029`), BiDi controls, and most default-ignorable formatting code points

Joiners and variation selectors needed by scripts and emoji remain allowed.

These rules apply to literal characters. Percent-encoded forms such as `%00` pass the parser unchanged. Applications and servers must check text after they decode it.

### Path Safety

The parser rejects these sequences in `path` without collapsing them:

- Consecutive slashes (`//`)
- Dot segments (`.` or `..`, including `%2e` in either case)
- Backslashes (`\`) and percent-encoded separators (`%2f` or `%5c` in either case)

A single trailing slash such as `/docs/` is allowed. Dot segments, `//`, `\`, `%2f`, and `%5c` are allowed inside `query` and `fragment`.

## Encoding Considerations

A valid `nak` URI follows RFC 3986 and contains US-ASCII characters only. A character outside US-ASCII is written as its UTF-8 bytes, each as an uppercase `%XX` escape. Percent-encoded text should represent valid UTF-8.

The NAK v0.1.0 client also accepts RFC 3987 IRIs carrying raw UTF-8 outside the forbidden set in `path`, `query`, and `fragment`. In v0.1.0, the client transmits those UTF-8 bytes directly on the wire without encoding them as `%XX`. It also accepts a `%` without two hex digits after it. Software that produces `nak` URIs should write only the RFC 3986 form.

## Semantics and Operations

A client connects to `nak-host` on `nak-port` (default 443) over QUIC or TLS 1.3 over TCP. The client verifies the server delegation certificate and the signed `.nak` application image against the publisher Ed25519 key.

The client sends the normalized `path` and remaining `query` on the wire. It strips `nak-key` and `#fragment` before transmission.

The first path segment can name an application on the server. Such a name has at most 64 characters, which are `a-z`, `0-9`, `-`, and `_`. The server compares it byte for byte. The client gives the rest of the path, the query, and the fragment to the application.

This scheme does not reserve `/.well-known/` URIs (RFC 8615). Paths starting with `/.well-known/` route like any other path.

A `#fragment` stays local to the client and does not cross the network. Per RFC 7595 Section 3.2, fragment meaning belongs to the application representation. In NAK apps, a matching element ID scrolls into view on load or route change.

## The `nak-key` Query Parameter

A `nak` URI may carry at most one `nak-key` query parameter. The parameter name matches lowercase `nak-key` only. Its value is 64 hex digits encoding the 32-byte Ed25519 genesis public key of the publisher. Hex digits are case-insensitive and normalize to lowercase.

The genesis key is the first key of a publisher, so a link stays valid after the publisher rotates to a new key. Duplicate `nak-key` parameters, missing values, and malformed hex values are rejected.

The client removes `nak-key` from `query` before sending the route and before the application reads it. If no non-empty parameters remain after removal, the client drops `?`. A bare trailing `?` with no `nak-key` remains part of the route.

## Normalization and Equivalence

Two `nak` URIs are equivalent when all of these normalized parts match:

- Scheme lowercased to `nak`
- DNS host lowercased with any single trailing dot stripped, or IP literal normalized per RFC 5952 with IPv4-mapped IPv6 converted to IPv4
- Port compared as a 16-bit integer (omitted port equals 443, and leading zeros are ignored)
- Empty path normalized to `/`
- `nak-key` compared as a 32-byte key regardless of hex case or query position (canonical output writes `nak-key` last)
- `path`, remaining `query` (including a bare trailing `?`), and `fragment` (where `#` differs from an absent fragment) compared byte for byte, so `%c3` and `%C3` differ

## Examples

### Valid URIs

- `nak://example.com` normalizes to `nak://example.com/`
- `NAK://Example.COM.:443/chat/room?sort=asc#top` normalizes to `nak://example.com/chat/room?sort=asc#top`
- `nak://[2001:db8::1]:9000/app` stays `nak://[2001:db8::1]:9000/app`
- `nak://[::ffff:127.0.0.1]/app` normalizes to `nak://127.0.0.1/app`
- `nak://example.com/docs/caf%C3%A9` stays `nak://example.com/docs/caf%C3%A9`
- `nak://example.com/app?a=1&nak-key=0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF` extracts the key, sends `/app?a=1`, and formats `nak-key` last in lowercase

### Lenient Input Accepted by NAK v0.1.0

- `nak://example.com:00443/app` normalizes to `nak://example.com/app`
- `nak://example.com/docs/café` is accepted as raw UTF-8 IRI input

### Invalid URIs

- `nak:/app` (missing authority)
- `nak:///app` (empty host)
- `nak://user@example.com/app` (userinfo is forbidden)
- `nak://example.com:/app` (empty port)
- `nak://example.com:0/app` (port zero)
- `nak://example.com:65536/app` (port above 65535)
- `nak://example.123/app` (all-digit final DNS label)
- `nak://exämple.com/app` (non-ASCII host)
- `nak://[fe80::1%25eth0]/app` (IPv6 zone identifier)
- `nak://169.254.169.254/app` (link-local IPv4 literal)
- `nak://example.com//app` (consecutive slashes)
- `nak://example.com/a/../b` (dot segment)
- `nak://example.com/%2e/app` (percent-encoded dot segment)
- `nak://example.com/a%2fb` (percent-encoded slash in path)
- `nak://example.com/?nak-key=abcd` (malformed `nak-key`)

## Interoperability Considerations

The NAK client can register as the handler of `nak` links for the current user. It uses the registry on Windows and an XDG desktop entry for `x-scheme-handler/nak` on Linux.

Web browsers limit `navigator.registerProtocolHandler` to safelisted schemes or `web+` prefixes. Web pages therefore invoke `nak://` through the OS protocol handler or an HTTPS launcher page.

The protocol defaults to port 443 with ALPN `nak/1`. Firewalls or proxies that block UDP or allow only HTTP ALPN values can disrupt connections.

## Security and Privacy Considerations

### Key Pinning and Hostile `nak-key` Links

Clients trust the key of a public host on first use and save the genesis key of its publisher. A public host is a DNS name other than `localhost`, or a globally reachable IP address. The saved key protects later visits against DNS or BGP hijacking even without `nak-key`.

If the key of a public host is already saved, a link with a different `nak-key` is rejected. The client offers to leave or to open the host with the saved key.

The key in a link is a statement of the author of the link. On a first visit, a hostile link can name the server and the key of an attacker. The same applies to `localhost` and private IP literals, whose keys are not saved. Users should trust a `nak-key` only when the link comes from a source they trust.

### DNS Rebinding and Local Network Targets

For DNS names other than `localhost`, clients discard resolved private, loopback, link-local, documentation, and reserved IP addresses. This check includes RFC 6052 NAT64-embedded private IPv4 addresses. If no globally reachable address remains, the connection fails. `localhost` must resolve strictly to loopback addresses.

Private and loopback IP literals (such as `127.0.0.1`, `192.168.0.0/16`, `10.0.0.0/8`, and `fd00::/8`) remain allowed for local development. A hostile link can therefore make the client connect to a host and port of the local network.

### Look-Alike Hosts

A host can look like another host, for example with `l` and `1` swapped. The NAK client shows internationalized names in their `xn--` form. A client that shows them in Unicode needs protection against look-alike characters.

### Links Opened from Browsers and Other Programs

A web page or another program can open a `nak` URI through the OS, so the client treats it as untrusted input. The registered command has a `--` separator before the URI. A crafted URI cannot pass command-line flags to the client.

### Path Traversal and Credential Leakage

The parser rejects `.`, `..`, `%2e`, `//`, `\`, `%2f`, and `%5c` in `path`. A path therefore cannot leave the application or the prefix that a server matched. A `nak` URI cannot hold a user name or password, since `userinfo@` is forbidden. The server does not receive `nak-key` or `#fragment`.

### Privacy

DNS queries reveal the hostname unless the system uses encrypted DNS. TLS 1.3 SNI exposes the hostname on the network.

After an application loads, the client gives it the locale, the UTC offset, and the size of the view. It also gives the dark mode, high contrast, and reduced motion preferences. The application can send these values to its server. The client saves the visited public hosts, their keys, and the date of each key on disk.

## References

- RFC 3986, Uniform Resource Identifier (URI) Generic Syntax
- RFC 3987, Internationalized Resource Identifiers (IRIs)
- RFC 5234, Augmented BNF for Syntax Specifications (ABNF)
- RFC 5890, Internationalized Domain Names for Applications (IDNA), Definitions and Document Framework
- RFC 5952, A Recommendation for IPv6 Address Text Representation
- RFC 6052, IPv6 Addressing of IPv4/IPv6 Translators
- RFC 7301, TLS Application-Layer Protocol Negotiation Extension
- RFC 7595, Guidelines and Registration Procedures for URI Schemes
- RFC 8446, The Transport Layer Security (TLS) Protocol Version 1.3
- RFC 8615, Well-Known Uniform Resource Identifiers (URIs)
- RFC 9000, QUIC, A UDP-Based Multiplexed and Secure Transport
- [`nak-abi/src/wire.rs`](../nak-abi/src/wire.rs), the messages of the `nak/1` protocol
