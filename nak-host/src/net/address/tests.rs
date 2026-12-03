use std::net::IpAddr;

use super::*;

#[test]
fn a_link_carries_its_key_in_one_nak_key_parameter_cut_out_of_the_route() {
    let key = "ab".repeat(KEY_SIZE);
    let rows = [
        ("nak://host", "/", None),
        ("nak://host?nak-key=KEY", "/", Some([0xAB; KEY_SIZE])),
        ("NAK://Host.Example./docs/page#top", "/docs/page", None),
        (
            "nak://host/feed?a=1&nak-key=KEY&b=2",
            "/feed?a=1&b=2",
            Some([0xAB; KEY_SIZE]),
        ),
        (
            "nak://host/feed?nak-key=KEY",
            "/feed",
            Some([0xAB; KEY_SIZE]),
        ),
        ("nak://host/feed?", "/feed?", None),
        (
            "nak://[::1]:9100/hello?nak-key=KEY",
            "/hello",
            Some([0xAB; KEY_SIZE]),
        ),
    ];
    for (link, route, expected_key) in rows {
        let link = link.replace("KEY", &key);
        let remote = RemoteAddress::parse(&link).unwrap_or_else(|error| panic!("{link}: {error}"));
        assert_eq!(remote.route(), route, "{link}");
        assert_eq!(remote.key(), expected_key.as_ref(), "{link}");
    }
    let remote = RemoteAddress::parse("NAK://Host.Example./docs").unwrap();
    assert_eq!(remote.host(), &Host::Name("host.example".to_owned()));
    assert_eq!(remote.port(), DEFAULT_PORT);
    assert_eq!(remote.to_string(), "nak://host.example/docs");
    let keyed = RemoteAddress::parse(&format!("nak://[::1]:9100/feed?a=1&nak-key={key}")).unwrap();
    assert_eq!(
        keyed.to_string(),
        format!("nak://[::1]:9100/feed?a=1&nak-key={key}")
    );
    assert_eq!(keyed.format_without_key(), "nak://[::1]:9100/feed?a=1");
    let bare = RemoteAddress::parse(&format!("nak://host/?nak-key={key}")).unwrap();
    assert_eq!(bare.to_string(), format!("nak://host/?nak-key={key}"));
}

#[test]
fn a_fragment_stays_out_of_the_wire_route_and_shares_its_budget_and_its_check() {
    let key = "ab".repeat(KEY_SIZE);
    let link = format!("nak://example.org/doom/level?x=1&nak-key={key}#y");
    let remote = RemoteAddress::parse(&link).unwrap();
    assert_eq!(remote.route(), "/doom/level?x=1");
    assert_eq!(remote.key(), Some(&[0xAB; KEY_SIZE]));
    assert_eq!(remote.fragment.as_deref(), Some("y"));
    assert_eq!(
        RemoteAddress::parse(&remote.to_string()),
        Ok(remote.clone())
    );
    assert_eq!(
        remote.format_without_key(),
        "nak://example.org/doom/level?x=1#y"
    );

    let empty_fragment = RemoteAddress::parse("nak://h/p#").unwrap();
    assert_eq!(empty_fragment.fragment.as_deref(), Some(""));
    assert_ne!(empty_fragment, RemoteAddress::parse("nak://h/p").unwrap());

    let long_path = format!("nak://h/{}#{}", "p".repeat(4000), "f".repeat(100));
    assert!(RemoteAddress::parse(&long_path).is_err());
    assert!(RemoteAddress::parse("nak://h/p#a\u{7}b").is_err());
}

#[test]
fn the_guest_route_is_the_path_after_the_slug_with_the_query_and_the_fragment() {
    let rows = [
        (
            "nak://example.org/doom/level?x=1#y",
            "doom",
            Some("/level?x=1#y"),
        ),
        ("nak://example.org/doom?x=1#top", "doom", Some("/?x=1#top")),
        ("nak://example.org/doom", "doom", Some("/")),
        ("nak://example.org/a/b?q#f", "", Some("/a/b?q#f")),
        ("nak://example.org/doomed", "doom", None),
    ];
    for (link, slug, expected) in rows {
        let remote = RemoteAddress::parse(link).unwrap();
        assert_eq!(
            remote.format_guest_route(slug).as_deref(),
            expected,
            "{link} with the slug {slug:?}"
        );
    }
}

#[test]
fn a_guest_route_keeps_the_host_the_port_and_the_key_and_a_route_past_the_budget_or_with_a_key_fails()
 {
    let key = "ab".repeat(KEY_SIZE);
    let link = format!("nak://example.org:9000/doom?nak-key={key}#top");
    let remote = RemoteAddress::parse(&link).unwrap();
    let level = remote.with_guest_route("doom", "/level?x=1#y").unwrap();
    assert_eq!(
        level.to_string(),
        format!("nak://example.org:9000/doom/level?x=1&nak-key={key}#y")
    );
    assert!(!level.is_same_document(&remote));
    assert!(level.is_same_document(&remote.with_guest_route("doom", "/level?x=1").unwrap()));
    let long = format!("/{}", "p".repeat(MAX_ROUTE_LEN));
    assert!(remote.with_guest_route("doom", &long).is_err());
    let carried = format!("/level?x=1&nak-key={key}");
    assert!(remote.with_guest_route("doom", &carried).is_err());
}

// Catches a search text that adds a key or a parameter to the request, a key of the engine that a search drops, a search
// past the route budget, and an engine whose own q or fragment would reach the request
#[test]
fn a_search_adds_its_text_as_one_encoded_q_and_keeps_the_key_and_the_parameters_of_the_engine() {
    let key = "ab".repeat(KEY_SIZE);
    let engine =
        RemoteAddress::parse_search_engine(&format!("nak://find.example/s?lang=en&nak-key={key}"))
            .unwrap();
    let search = engine
        .with_search_query(&format!("a&nak-key={key}"))
        .unwrap();
    assert_eq!(search.route(), format!("/s?lang=en&q=a%26nak-key%3D{key}"));
    assert_eq!(search.key(), Some(&[0xAB; KEY_SIZE]));
    assert_eq!(RemoteAddress::parse(&search.to_string()), Ok(search));
    let bare = RemoteAddress::parse_search_engine("nak://find.example").unwrap();
    assert_eq!(bare.with_search_query("rust").unwrap().route(), "/?q=rust");
    assert_eq!(
        engine.with_search_query(&"x".repeat(MAX_ROUTE_LEN)),
        Err(SEARCH_TOO_LONG.to_owned())
    );
    for refused in ["https://x", "nak://x/#f", "nak://x/?q=1", "nak://x/?a=1&q"] {
        assert!(
            RemoteAddress::parse_search_engine(refused).is_err(),
            "{refused}"
        );
    }
}

#[test]
fn a_link_off_the_rules_of_the_host_the_port_the_key_or_the_route_does_not_parse() {
    let key = "ab".repeat(KEY_SIZE);
    let rejected = [
        format!("nak://host/?nak-key={}", &key[1..]),
        format!("nak://host/?nak-key={key}0"),
        format!("nak://host/?nak-key={}g", &key[1..]),
        format!("nak://host/?nak-key={key}&nak-key={key}"),
        "nak://host/?nak-key".to_owned(),
        "nak:///hello".to_owned(),
        "nak://host:0/hello".to_owned(),
        "nak://host:65536/hello".to_owned(),
        "nak://host:/hello".to_owned(),
        "nak://::1/hello".to_owned(),
        "nak://[::1/hello".to_owned(),
        "nak://[fe80::1%25eth0]/hello".to_owned(),
        "nak://127.0.0.1./hello".to_owned(),
        "nak://exämple.com/hello".to_owned(),
        "nak://-host/hello".to_owned(),
        "nak://0.0.0.0/hello".to_owned(),
        "nak://169.254.169.254/hello".to_owned(),
        "nak://224.0.0.1/hello".to_owned(),
        "nak://255.255.255.255/hello".to_owned(),
        "nak://[::]/hello".to_owned(),
        "nak://[fe80::1]/hello".to_owned(),
        "nak://[ff02::1]/hello".to_owned(),
        "nak://[::ffff:169.254.0.1]/hello".to_owned(),
        "nak://[::ffff:0:127.0.0.1]/hello".to_owned(),
        "nak://[64:ff9b::169.254.169.254]/hello".to_owned(),
        "nak://[64:ff9b::0.0.0.0]/hello".to_owned(),
        "nak://[64:ff9b::224.0.0.1]/hello".to_owned(),
        "nak://host/a b".to_owned(),
        "nak://host/a\u{7}b".to_owned(),
        "nak://nak.example//hello".to_owned(),
        "nak://host/a/../b".to_owned(),
        "nak://host/./doom".to_owned(),
        "nak://h/%2e/doom".to_owned(),
        format!("nak://host/{}", "p".repeat(MAX_ROUTE_LEN)),
        "http://host/hello".to_owned(),
    ];
    for link in rejected {
        assert!(RemoteAddress::parse(&link).is_err(), "{link}");
    }
    for link in [
        "nak://127.0.0.1/hello",
        "nak://[::1]/hello",
        "nak://[::ffff:127.0.0.1]/hello",
        "nak://[64:ff9b::c0a8:101]/hello",
        "nak://192.168.1.5:9000/hello",
        "nak://100.64.0.7/hello",
        "nak://[fd00::5]/hello",
        "nak://xn--bcher-kva.example/hello",
        "nak://localhost/hello",
    ] {
        assert!(RemoteAddress::parse(link).is_ok(), "{link}");
    }
    assert_eq!(
        RemoteAddress::parse("nak://[::ffff:127.0.0.1]/hello")
            .unwrap()
            .host(),
        &Host::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert!(matches!(
        RemoteAddress::parse("nak://[64:ff9b::c0a8:101]/hello")
            .unwrap()
            .host(),
        Host::Ip(IpAddr::V6(_))
    ));
}

#[test]
fn a_name_reaches_global_addresses_only_and_localhost_reaches_loopback_only() {
    let ip = |text: &str| text.parse::<IpAddr>().unwrap();
    for text in [
        "0.1.2.3",
        "10.0.0.1",
        "100.64.0.1",
        "127.0.0.1",
        "169.254.1.1",
        "172.16.0.1",
        "192.0.0.8",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.0.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "::",
        "::ffff:10.0.0.1",
        "::ffff:0:127.0.0.1",
        "64:ff9b:1::1",
        "64:ff9b::7f00:1",
        "100::1",
        "2001::1",
        "2001:db8::1",
        "3fff::1",
        "2002::1",
        "5f00::1",
        "fc00::1",
    ] {
        assert!(!is_globally_reachable(ip(text)), "{text}");
    }
    for text in [
        "1.1.1.1",
        "8.8.8.8",
        "100.128.0.1",
        "2606:4700::1111",
        "64:ff9b::808:808",
    ] {
        assert!(is_globally_reachable(ip(text)), "{text}");
    }

    let name = Host::Name("nak.example".to_owned());
    assert_eq!(
        filter_resolved(
            &name,
            vec![ip("10.0.0.1"), ip("2606:4700::1"), ip("1.1.1.1")]
        ),
        Ok(vec![ip("1.1.1.1"), ip("2606:4700::1")])
    );
    assert!(filter_resolved(&name, vec![ip("127.0.0.1"), ip("192.168.1.1")]).is_err());
    let localhost = Host::Name(LOCALHOST.to_owned());
    assert_eq!(
        filter_resolved(&localhost, vec![ip("::1"), ip("127.0.0.1")]),
        Ok(vec![ip("127.0.0.1"), ip("::1")])
    );
    assert!(filter_resolved(&localhost, vec![ip("127.0.0.1"), ip("192.168.1.1")]).is_err());
}

#[test]
fn the_title_of_a_loading_link_is_its_first_segment_or_its_host() {
    for (link, title) in [
        ("nak://nak.example/docs/page?x=1", "docs"),
        ("nak://nak.example/?x=1", "nak.example"),
        ("nak://[::1]:9000", "[::1]"),
    ] {
        assert_eq!(
            RemoteAddress::parse(link).unwrap().format_title(),
            title,
            "{link}"
        );
    }
}
