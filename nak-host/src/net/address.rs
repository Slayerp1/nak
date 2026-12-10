//! Parser and formatter for `nak/1` URLs, pinned `nak-key` query parameters, the `q` parameter of a search, the
//! `#fragment` kept in the client, and target IP reachability rules. Literal IPs allow local dev ranges, while DNS names
//! other than `localhost` must resolve to globally reachable IPs.

use std::borrow::Cow;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use nak_abi::delegation::validate_dns_name;
use nak_abi::route::{RouteError, RouteParts, split_route, strip_slug, write_app_route, write_percent_encoded};
use nak_abi::wire::{DEFAULT_PORT, MAX_ROUTE_BYTES};
use nak_abi::{PUBKEY_HEX_LEN, PubkeyHexError, decode_pubkey_hex, encode_pubkey_hex};

const NAK_SCHEME: &str = "nak://";
const KEY_PARAMETER: &str = "nak-key";
const SEARCH_QUERY_PARAMETER: &str = "q";
const SEARCH_TOO_LONG: &str = "the search text is too long";
const KEY_BYTES: usize = 32;
const LOCALHOST: &str = "localhost";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Host {
    Name(String),
    Ip(IpAddr),
}

impl Host {
    pub fn format_server_name(&self) -> String {
        match self {
            Self::Name(name) => name.clone(),
            Self::Ip(ip) => ip.to_string(),
        }
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) => f.write_str(name),
            Self::Ip(IpAddr::V4(v4)) => write!(f, "{v4}"),
            Self::Ip(IpAddr::V6(v6)) => write!(f, "[{v6}]"),
        }
    }
}

#[rustfmt::skip]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteAddress {
    host     : Host,
    port     : u16,
    /// Normalized `/path?query` sent on the wire, stripped of `nak-key` and any `#fragment`.
    route    : String,
    key      : Option<[u8; KEY_BYTES]>,
    /// `Some("")` keeps an address that ends in `#` apart from one without it.
    fragment : Option<String>,
}

pub struct AppAddressEnds {
    pub origin: String,
    pub key_query: String,
}

impl RemoteAddress {
    pub fn parse(text: &str) -> Result<Self, String> {
        let rest =
            strip_scheme(text, NAK_SCHEME).ok_or_else(|| format!("URL '{text}' must start with {NAK_SCHEME}"))?;
        let location = split_route(rest);
        let authority_end = location.path.find('/').unwrap_or(location.path.len());
        let (authority, path) = location.path.split_at(authority_end);
        let (host, port) = parse_authority(authority, text)?;
        let port = port.unwrap_or(DEFAULT_PORT);
        let path = if path.is_empty() { "/" } else { path };
        let (query, key) = match location.query {
            Some(query) => cut_key(query, text)?,
            None => (None, None),
        };
        let parts = RouteParts {
            path,
            query: query.as_deref(),
            fragment: location.fragment,
        };
        Self::from_route_parts(host, port, parts, key, text)
    }

    /// The address of a search app, refused with a fragment or a `q` parameter, so the request of a search holds one `q`.
    pub fn parse_search_engine(text: &str) -> Result<Self, String> {
        let engine = Self::parse(text)?;
        if engine.fragment.is_some() {
            return Err(format!("the search address {text} holds a fragment"));
        }
        if holds_parameter(split_route(&engine.route).query, SEARCH_QUERY_PARAMETER) {
            return Err(format!(
                "the search address {text} holds a '{SEARCH_QUERY_PARAMETER}' parameter"
            ));
        }
        Ok(engine)
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn route(&self) -> &str {
        &self.route
    }

    pub fn key(&self) -> Option<&[u8; KEY_BYTES]> {
        self.key.as_ref()
    }

    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    pub fn has_public_host(&self) -> bool {
        match &self.host {
            Host::Name(name) => is_public_server_name(name),
            Host::Ip(ip) => is_globally_reachable(*ip),
        }
    }

    pub fn clone_without_key(&self) -> Self {
        Self {
            key: None,
            ..self.clone()
        }
    }

    pub fn format_without_key(&self) -> String {
        let mut text = String::new();
        let _ = self.write_location(&mut text);
        if let Some(fragment) = &self.fragment {
            text.push('#');
            text.push_str(fragment);
        }
        text
    }

    pub fn format_title(&self) -> Cow<'_, str> {
        let path = self.route.split('?').next().unwrap_or_default();
        let rest = path.strip_prefix('/').unwrap_or(path);
        match rest.split('/').next() {
            Some(segment) if !segment.is_empty() => Cow::Borrowed(segment),
            _ => self.format_host(),
        }
    }

    pub fn format_host(&self) -> Cow<'_, str> {
        match &self.host {
            Host::Name(name) => Cow::Borrowed(name),
            host => Cow::Owned(host.to_string()),
        }
    }

    pub fn format_host_with_port(&self) -> String {
        format_host_with_port(&self.host.format_server_name(), self.port)
    }

    pub fn format_app_address_ends(&self) -> AppAddressEnds {
        let mut origin = String::new();
        let _ = self.write_origin(&mut origin);
        origin.push('/');
        let mut key_query = String::new();
        let _ = self.write_key_parameter(&mut key_query, '?');
        AppAddressEnds { origin, key_query }
    }

    pub fn with_guest_route(&self, slug: &str, route: &str) -> Result<Self, String> {
        let mut path = String::new();
        let _ = write_app_route(&mut path, slug, route);
        let parts = split_route(&path);
        if holds_parameter(parts.query, KEY_PARAMETER) {
            return Err(format!("the route {path} holds a '{KEY_PARAMETER}' parameter"));
        }
        Self::from_route_parts(self.host.clone(), self.port, parts, self.key, &path)
    }

    /// The encoder escapes `&` and `=`, so a search text cannot add a parameter or a key.
    pub fn with_search_query(&self, text: &str) -> Result<Self, String> {
        let parts = split_route(&self.route);
        let mut query = parts.query.unwrap_or_default().to_owned();
        if !query.is_empty() {
            query.push('&');
        }
        query.push_str(SEARCH_QUERY_PARAMETER);
        query.push('=');
        let _ = write_percent_encoded(&mut query, text.as_bytes());
        let search = RouteParts {
            path: parts.path,
            query: Some(&query),
            fragment: None,
        };
        Self::from_route_parts(self.host.clone(), self.port, search, self.key, text)
            .map_err(|_| SEARCH_TOO_LONG.to_owned())
    }

    pub fn is_same_document(&self, other: &Self) -> bool {
        self.host == other.host && self.port == other.port && self.route == other.route && self.key == other.key
    }

    /// `None` when `slug` does not head the path.
    pub fn format_guest_route(&self, slug: &str) -> Option<String> {
        let parts = split_route(&self.route);
        let route = RouteParts {
            path: strip_slug(parts.path, slug)?,
            query: parts.query,
            fragment: self.fragment.as_deref(),
        };
        Some(route.to_string())
    }

    fn from_route_parts(
        host: Host,
        port: u16,
        parts: RouteParts<'_>,
        key: Option<[u8; KEY_BYTES]>,
        text: &str,
    ) -> Result<Self, String> {
        parts.validate().map_err(|error| format_route_error(error, text))?;
        Ok(Self {
            host,
            port,
            route: RouteParts {
                fragment: None,
                ..parts
            }
            .to_string(),
            key,
            fragment: parts.fragment.map(str::to_owned),
        })
    }

    fn write_location(&self, out: &mut impl fmt::Write) -> fmt::Result {
        self.write_origin(out)?;
        out.write_str(&self.route)
    }

    fn write_origin(&self, out: &mut impl fmt::Write) -> fmt::Result {
        write!(out, "{NAK_SCHEME}{}", self.host)?;
        if self.port != DEFAULT_PORT {
            write!(out, ":{}", self.port)?;
        }
        Ok(())
    }

    fn write_key_parameter(&self, out: &mut impl fmt::Write, separator: char) -> fmt::Result {
        let Some(key) = &self.key else {
            return Ok(());
        };
        write!(out, "{separator}{KEY_PARAMETER}=")?;
        encode_pubkey_hex(key)
            .into_iter()
            .try_for_each(|digit| out.write_char(char::from(digit)))
    }
}

impl fmt::Display for RemoteAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_location(f)?;
        let separator = if self.route.contains('?') { '&' } else { '?' };
        self.write_key_parameter(f, separator)?;
        if let Some(fragment) = &self.fragment {
            write!(f, "#{fragment}")?;
        }
        Ok(())
    }
}

pub fn is_nak_address(text: &str) -> bool {
    strip_scheme(text, NAK_SCHEME).is_some()
}

/// The host and the port of an authority taken from `text`, checked by the rules of the host of a nak address, so a link
/// to the web refuses the hosts that a link to a server refuses.
pub fn parse_authority(authority: &str, text: &str) -> Result<(Host, Option<u16>), String> {
    let (host, port) = split_authority(authority, text)?;
    let host = parse_host(host, text)?;
    let port = port
        .map(|port| {
            port.bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| port.parse().ok())
                .flatten()
                .filter(|&port| port != 0)
                .ok_or_else(|| format!("invalid port '{port}' in {text}"))
        })
        .transpose()?;
    Ok((host, port))
}

pub fn format_host_with_port(server_name: &str, port: u16) -> String {
    let host = if server_name.contains(':') {
        Cow::Owned(format!("[{server_name}]"))
    } else {
        Cow::Borrowed(server_name)
    };
    if port == DEFAULT_PORT {
        host.into_owned()
    } else {
        format!("{host}:{port}")
    }
}

/// Whether the key of a host of this server name is saved and checked on a load.
pub fn is_public_server_name(server_name: &str) -> bool {
    match server_name.parse::<IpAddr>() {
        Ok(ip) => is_globally_reachable(ip),
        Err(_) => server_name != LOCALHOST,
    }
}

/// Filters and orders resolved IPs for `host` (IPv4 before IPv6), enforcing loopback or global reachability rules.
pub fn filter_resolved(host: &Host, resolved: Vec<IpAddr>) -> Result<Vec<IpAddr>, String> {
    let mut addresses: Vec<IpAddr> = match host {
        Host::Ip(ip) => return Ok(vec![ip.to_canonical()]),
        Host::Name(name) if name == LOCALHOST => {
            if resolved.iter().any(|ip| !ip.to_canonical().is_loopback()) {
                return Err(format!("{LOCALHOST} resolved to a non-loopback address"));
            }
            resolved.into_iter().map(|ip| ip.to_canonical()).collect()
        }
        Host::Name(name) => {
            let reachable: Vec<IpAddr> = resolved
                .into_iter()
                .filter(|&ip| is_globally_reachable(ip))
                .map(|ip| ip.to_canonical())
                .collect();
            if reachable.is_empty() {
                return Err(format!("{name} resolved only to private or reserved addresses"));
            }
            reachable
        }
    };
    addresses.sort_by_key(IpAddr::is_ipv6);
    addresses.dedup();
    Ok(addresses)
}

/// Returns `true` if `ip` is globally routable, checking RFC 6052 well-known NAT64 addresses by their embedded IPv4.
pub fn is_globally_reachable(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => is_global_v4(v4),
        IpAddr::V6(v6) => {
            let [s0, s1, s2, s3, s4, s5, s6, s7] = v6.segments();
            if (s0, s1, s2, s3, s4, s5) == (0x64, 0xFF9B, 0, 0, 0, 0) {
                let [a, b] = s6.to_be_bytes();
                let [c, d] = s7.to_be_bytes();
                return is_global_v4(Ipv4Addr::new(a, b, c, d));
            }
            let is_reserved = (s0, s1, s2, s3, s4, s5) == (0, 0, 0, 0, 0, 0)
                || (s0, s1, s2, s3, s4, s5) == (0, 0, 0, 0, 0xFFFF, 0)
                || (s0, s1, s2) == (0x64, 0xFF9B, 1)
                || (s0, s1, s2, s3) == (0x100, 0, 0, 0)
                || (s0 == 0x2001 && s1 < 0x200)
                || (s0, s1) == (0x2001, 0xDB8)
                || (s0 == 0x3FFF && s1 < 0x1000)
                || s0 == 0x2002
                || s0 == 0x5F00
                || s0 >= 0xFC00;
            !is_reserved
        }
    }
}

pub fn strip_scheme<'a>(text: &'a str, scheme: &str) -> Option<&'a str> {
    text.get(..scheme.len())
        .filter(|head| head.eq_ignore_ascii_case(scheme))
        .and_then(|_| text.get(scheme.len()..))
}

fn is_global_v4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    let is_reserved = a == 0
        || a == 10
        || (a == 100 && b & 0xC0 == 64)
        || a == 127
        || (a, b) == (169, 254)
        || (a == 172 && b & 0xF0 == 16)
        || (a, b, c) == (192, 0, 0)
        || (a, b, c) == (192, 0, 2)
        || (a, b, c) == (192, 88, 99)
        || (a, b) == (192, 168)
        || (a == 198 && b & 0xFE == 18)
        || (a, b, c) == (198, 51, 100)
        || (a, b, c) == (203, 0, 113)
        || a >= 224;
    !is_reserved
}

/// Validates literal IP addresses under dev rules, allowing loopback and LAN ranges while rejecting unspecified,
/// link-local, and multicast ranges.
fn validate_literal(ip: IpAddr, full: &str) -> Result<IpAddr, String> {
    let canonical = ip.to_canonical();
    let is_refused = match canonical {
        IpAddr::V4(v4) => is_refused_literal_v4(v4),
        IpAddr::V6(v6) => {
            let [s0, s1, s2, s3, s4, s5, s6, s7] = v6.segments();
            if (s0, s1, s2, s3, s4, s5) == (0x64, 0xFF9B, 0, 0, 0, 0) {
                let [a, b] = s6.to_be_bytes();
                let [c, d] = s7.to_be_bytes();
                is_refused_literal_v4(Ipv4Addr::new(a, b, c, d))
            } else {
                let is_unspecified_or_siit = ((s0, s1, s2, s3, s4, s5) == (0, 0, 0, 0, 0, 0) && !v6.is_loopback())
                    || (s0, s1, s2, s3, s4, s5) == (0, 0, 0, 0, 0xFFFF, 0);
                is_unspecified_or_siit || s0 & 0xFFC0 == 0xFE80 || s0 & 0xFF00 == 0xFF00
            }
        }
    };
    if is_refused {
        return Err(format!(
            "cannot connect to {ip} in {full}: unspecified, link-local, and multicast addresses are rejected"
        ));
    }
    Ok(canonical)
}

fn is_refused_literal_v4(v4: Ipv4Addr) -> bool {
    let [a, b, ..] = v4.octets();
    a == 0 || (a, b) == (169, 254) || a >= 224
}

fn holds_parameter(query: Option<&str>, name: &str) -> bool {
    (query.into_iter().flat_map(|query| query.split('&')))
        .any(|parameter| parameter.split_once('=').map_or(parameter, |(key, _)| key) == name)
}

fn format_route_error(error: RouteError, text: &str) -> String {
    match error {
        RouteError::TooLong => {
            format!("the path, query and fragment of {text} pass the {MAX_ROUTE_BYTES}-byte limit")
        }
        RouteError::Character(ch) => {
            format!("{text} contains the character U+{:04X}", u32::from(ch))
        }
        RouteError::DotSegment => format!("the path of {text} holds a . or .. segment"),
        RouteError::EmptySegment => format!("the path of {text} holds an empty segment (//)"),
        RouteError::Separator => format!("the path of {text} holds a \\, %2f or %5c"),
        _ => format!("the route of {text} is not valid"),
    }
}

fn split_authority<'a>(authority: &'a str, text: &str) -> Result<(&'a str, Option<&'a str>), String> {
    if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((host, after)) = bracketed.split_once(']') else {
            return Err(format!("unclosed '[' around IPv6 host in {text}"));
        };
        let port = match after {
            "" => None,
            _ => Some(
                after
                    .strip_prefix(':')
                    .ok_or_else(|| format!("unexpected '{after}' after host in {text}"))?,
            ),
        };
        return Ok((authority.get(..host.len() + 2).unwrap_or(authority), port));
    }
    Ok(match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    })
}

fn parse_host(host: &str, full: &str) -> Result<Host, String> {
    if host.is_empty() {
        return Err(format!("missing host in {full}"));
    }
    if host.contains('%') {
        return Err(format!("IPv6 zone identifiers are unsupported in {full}"));
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        let v6: Ipv6Addr = inner
            .parse()
            .map_err(|_| format!("invalid IPv6 address '{host}' in {full}"))?;
        return validate_literal(IpAddr::V6(v6), full).map(Host::Ip);
    }
    // @SECURITY Parse IPv4 literals before stripping a trailing dot so `127.0.0.1.` is rejected as an all-digit TLD
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return validate_literal(IpAddr::V4(v4), full).map(Host::Ip);
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    if !name.is_ascii() {
        return Err(format!(
            "non-ASCII host '{host}' in {full} (encode internationalized domain names with xn-- Punycode)"
        ));
    }
    let name = name.to_ascii_lowercase();
    validate_dns_name(&name).map_err(|_| format!("invalid host name '{host}' in {full}"))?;
    Ok(Host::Name(name))
}

/// Extracts at most one `nak-key` query parameter (64 hex digits), omitting `?` when the remaining query is empty.
fn cut_key(query: &str, full: &str) -> Result<(Option<String>, Option<[u8; KEY_BYTES]>), String> {
    let mut kept = Vec::new();
    let mut key = None;
    for parameter in query.split('&') {
        let name = parameter.split_once('=').map_or(parameter, |(name, _)| name);
        if name != KEY_PARAMETER {
            kept.push(parameter);
            continue;
        }
        let Some((_, value)) = parameter.split_once('=') else {
            return Err(format!("missing value for '{KEY_PARAMETER}' in {full}"));
        };
        let parsed = decode_pubkey_hex(value).map_err(|error| match error {
            PubkeyHexError::WrongLength(len) => {
                format!("'{KEY_PARAMETER}' in {full} has {len} characters, expected {PUBKEY_HEX_LEN} hex digits")
            }
            PubkeyHexError::InvalidHexDigit => {
                format!("'{KEY_PARAMETER}' in {full} contains a non-hex character")
            }
            _ => format!("'{KEY_PARAMETER}' in {full} is not a valid public key"),
        })?;
        if key.replace(parsed).is_some() {
            return Err(format!("duplicate '{KEY_PARAMETER}' parameter in {full}"));
        }
    }
    if key.is_some() && kept.iter().all(|parameter| parameter.is_empty()) {
        return Ok((None, key));
    }
    Ok((Some(kept.join("&")), key))
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(test)]
mod tests;
