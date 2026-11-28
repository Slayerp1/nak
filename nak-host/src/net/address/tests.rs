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
        ("nak://nak.example//hello", "nak.example"),
        ("nak://[::1]:9000", "[::1]"),
    ] {
        assert_eq!(
            RemoteAddress::parse(link).unwrap().format_title(),
            title,
            "{link}"
        );
    }
}
