#![expect(clippy::expect_used, reason = "a fuzz harness reports a finding by panicking")]

use super::*;

const IPV6_BYTES: usize = 16;
const RESOLVED_NAME: &str = "nak.example";
const NAME_DELIMITERS: [char; 8] = ['/', '?', '#', '@', ':', '[', ']', '%'];

pub(crate) fn check_address(data: &[u8]) {
    if let Some(octets) = data.first_chunk::<IPV6_BYTES>() {
        let [a, b, c, d, ..] = *octets;
        check_reachability(Ipv6Addr::from(*octets), Ipv4Addr::new(a, b, c, d));
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let _ = is_nak_address(text);
    // The fuzz target builds this module from its file without the address bar, so the corpus replay of the tests checks it
    #[cfg(test)]
    crate::typed_address::tests::check_bar_text(text);
    let Ok(parsed) = RemoteAddress::parse(text) else {
        return;
    };
    assert!(parsed.route().starts_with('/'));
    assert!(parsed.route().len() <= MAX_ROUTE_BYTES);
    assert!(!parsed.route().contains('#'));
    assert_ne!(parsed.port(), 0);
    let _ = parsed.format_title();
    let _ = parsed.format_host();
    let shown = parsed.to_string();
    assert_eq!(
        RemoteAddress::parse(&shown),
        Ok(parsed.clone()),
        "{text:?} shown as {shown:?}"
    );
    let bare = RemoteAddress::parse(&parsed.format_without_key()).expect("an address parses without its key");
    assert_eq!(bare, parsed.clone_without_key());
    let guest_route = parsed.format_guest_route("").expect("the root app takes every path");
    match &parsed.fragment {
        Some(fragment) => assert_eq!(guest_route, format!("{}#{fragment}", parsed.route())),
        None => assert_eq!(guest_route, parsed.route()),
    }
    if let Host::Name(name) = parsed.host() {
        assert!(name.is_ascii() && !name.contains(NAME_DELIMITERS));
    }
}

fn check_reachability(v6: Ipv6Addr, v4: Ipv4Addr) {
    let ip = IpAddr::V6(v6);
    let name = Host::Name(RESOLVED_NAME.to_owned());
    if let Ok(kept) = filter_resolved(&name, vec![ip, IpAddr::V4(v4)]) {
        assert!(kept.into_iter().all(is_globally_reachable));
    }
    if is_globally_reachable(ip) {
        assert!(!v6.is_loopback() && !v6.is_unspecified() && !v6.is_multicast());
        if let Some(mapped) = v6.to_ipv4_mapped() {
            assert!(!mapped.is_private() && !mapped.is_loopback());
        }
    }
}
