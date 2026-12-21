use std::net::{Ipv4Addr, Ipv6Addr};

use nak_abi::rotation::PublisherIdentity;
use nak_abi::wire::{
    MAX_RESPONSE_BYTES, MAX_SQE_META_PAIRS, MAX_UPSTREAM_META_BYTES, MAX_UPSTREAM_META_PAIRS, OUTCOME_OK,
    WIRE_OP_QUERY, WIRE_OP_STREAM, validate_meta_bytes, validate_upstream_request_header,
};
use nak_pack::derive_pubkey;

use super::*;
use crate::router::Reply;
use crate::test_support::{PUBLISHER_KEY, TempDir, build_image};

#[test]
fn the_four_forms_of_the_flag_parse_with_their_address_forms() {
    let ip = |text: &str| UpstreamAddress::Ip(text.parse().unwrap());
    let rows: [(&str, &str, Option<&str>, UpstreamAddress); 5] = [
        ("127.0.0.1:9001", "", None, ip("127.0.0.1:9001")),
        ("chat=[::1]:9001", "chat", None, ip("[::1]:9001")),
        (
            "chat:/api/v1=10.0.0.2:9001",
            "chat",
            Some("/api/v1"),
            ip("10.0.0.2:9001"),
        ),
        ("/api=192.0.2.7:443", "", Some("/api"), ip("192.0.2.7:443")),
        (
            "chat-2_b=[2001:db8::1]:9001",
            "chat-2_b",
            None,
            ip("[2001:db8::1]:9001"),
        ),
    ];
    for (text, slug, prefix, address) in rows {
        let upstream = parse_upstream(text).unwrap_or_else(|error| panic!("{text} {error}"));
        assert_eq!(&*upstream.slug, slug, "{text}");
        assert_eq!(upstream.prefix.as_deref(), prefix, "{text}");
        assert_eq!(upstream.address, address, "{text}");
    }
    let unix = parse_upstream("chat=unix:/run/chat.sock");
    #[cfg(unix)]
    assert_eq!(unix.unwrap().address, UpstreamAddress::Unix("/run/chat.sock".into()));
    #[cfg(not(unix))]
    assert!(unix.err().unwrap().contains("Unix sockets"));
    assert_eq!(ip("[::1]:9001").to_string(), "[::1]:9001");
}

#[test]
fn a_spec_a_prefix_or_an_address_outside_the_forms_stops_the_startup() {
    let long_prefix = format!("/{}", "p".repeat(MAX_ROUTE_BYTES));
    let long_spec = format!("{long_prefix}=127.0.0.1:9001");
    let rows: [(&str, &str); 28] = [
        ("=127.0.0.1:9001", "names neither an app nor a prefix"),
        (":/api=127.0.0.1:9001", "names an empty app before ':'"),
        ("chat:=127.0.0.1:9001", "does not start with '/'"),
        ("chat:api=127.0.0.1:9001", "does not start with '/'"),
        ("/=127.0.0.1:9001", "has an empty segment"),
        ("/api/=127.0.0.1:9001", "has an empty segment"),
        ("//api=127.0.0.1:9001", "has an empty segment"),
        ("/a/./b=127.0.0.1:9001", "has a '.' or '..' segment"),
        ("/a/..=127.0.0.1:9001", "has a '.' or '..' segment"),
        ("/a b=127.0.0.1:9001", "holds a space"),
        ("/a\tb=127.0.0.1:9001", "holds a space"),
        ("/a\x01b=127.0.0.1:9001", "holds a space"),
        ("/a\x7Fb=127.0.0.1:9001", "holds a space"),
        ("/a?b=127.0.0.1:9001", "holds a space"),
        ("/a#b=127.0.0.1:9001", "holds a space"),
        ("/a\\b=127.0.0.1:9001", "holds a space"),
        (&long_spec, "is longer than a route"),
        ("Chat=127.0.0.1:9001", "a slug holds a-z"),
        ("ch/at=127.0.0.1:9001", "a slug holds a-z"),
        ("localhost:9001", "does not resolve host names"),
        ("chat=example.com:443", "does not resolve host names"),
        ("127.0.0.1", "does not resolve host names"),
        ("127.0.0.1:0", "has port 0"),
        ("0.0.0.0:9001", "unspecified, multicast or broadcast"),
        ("[::]:9001", "unspecified, multicast or broadcast"),
        ("224.0.0.1:9001", "unspecified, multicast or broadcast"),
        ("255.255.255.255:9001", "unspecified, multicast or broadcast"),
        ("[::ffff:255.255.255.255]:9001", "unspecified, multicast or broadcast"),
    ];
    for (text, reason) in rows {
        let error = parse_upstream(text).err().unwrap_or_else(|| panic!("{text}"));
        assert!(error.contains(reason), "{text} {error}");
        assert!(error.starts_with("--upstream '"), "{text} {error}");
    }
    let relative = parse_upstream("unix:run/chat.sock").err().unwrap();
    #[cfg(unix)]
    assert!(relative.contains("relative unix: path"), "{relative}");
    #[cfg(unix)]
    assert!(
        parse_upstream(&format!("unix:/{}", "s".repeat(200)))
            .err()
            .unwrap()
            .contains("a length past the limit of this system")
    );
    #[cfg(not(unix))]
    assert!(relative.contains("Unix sockets"), "{relative}");
}

#[test]
fn the_listener_of_a_router_binds_a_loopback_address_or_a_unix_path_and_refuses_any_other_address() {
    let ip = |text: &str| UpstreamAddress::Ip(text.parse().unwrap());
    for text in ["127.0.0.1:9701", "[::1]:9701", "127.8.9.10:9701", "127.0.0.1:0"] {
        assert_eq!(parse_listen_address(text), Ok(ip(text)), "{text}");
    }
    for text in [
        "10.0.0.2:9701",
        "192.0.2.7:9701",
        "[2001:db8::1]:9701",
        "0.0.0.0:9701",
        "[::]:9701",
        "localhost:9701",
        "127.0.0.1",
    ] {
        let error = parse_listen_address(text).err().unwrap_or_else(|| panic!("{text}"));
        assert!(
            error.starts_with(&format!("--listen '{text}' is not a loopback address")),
            "{text} {error}"
        );
    }
    let unix = parse_listen_address("unix:/run/studio.sock");
    #[cfg(unix)]
    assert_eq!(unix, Ok(UpstreamAddress::Unix("/run/studio.sock".into())));
    #[cfg(not(unix))]
    assert!(unix.err().unwrap().contains("Unix sockets"));
}

#[test]
fn a_prefix_matches_its_path_and_the_paths_under_it_byte_for_byte() {
    let upstream = parse_upstream("chat:/api=127.0.0.1:9001").unwrap();
    for (route, is_match) in [
        ("/api", true),
        ("/api/feed", true),
        ("/api?x=1", true),
        ("/api/?x=1", true),
        ("/apix", false),
        ("/ap", false),
        ("/%61pi", false),
        ("/static/api", false),
        ("/", false),
    ] {
        assert_eq!(upstream.matches(route), is_match, "{route}");
    }
    let whole = parse_upstream("chat=127.0.0.1:9001").unwrap();
    assert!(whole.matches("/") && whole.matches("/anything?x"));
}

#[test]
fn an_upstream_needs_an_app_of_the_catalog_and_is_the_one_dynamic_backend_of_its_app() {
    let dir = TempDir::create("upstream-apps");
    dir.write("hello.nak", &build_image(&PUBLISHER_KEY, Some("hello")));
    let publisher = PublisherIdentity::unrotated(derive_pubkey(&PUBLISHER_KEY));
    let bare = Catalog::load_folder(dir.path(), &publisher, &mut Vec::new()).unwrap();
    let parse = |catalog: &Catalog, texts: &[&str]| {
        let texts: Vec<String> = texts.iter().map(|text| (*text).to_owned()).collect();
        Upstreams::parse(&texts, &[], catalog, None, &[])
    };
    let rows: [(&[&str], &str); 5] = [
        (&["absent=127.0.0.1:9001"], "the app 'absent', which needs absent.nak"),
        (&["127.0.0.1:9001"], "the root app, which needs index.nak"),
        (&["/api=127.0.0.1:9001"], "the root app, which needs index.nak"),
        (
            &["hello=127.0.0.1:9001", "hello:/api=127.0.0.1:9002"],
            "the app 'hello' has two --upstream flags",
        ),
        (
            &["hello:/a=127.0.0.1:9001", "hello:/b=127.0.0.1:9001"],
            "the app 'hello' has two --upstream flags",
        ),
    ];
    for (texts, reason) in rows {
        let error = parse(&bare, texts).err().unwrap();
        assert!(error.contains(reason), "{texts:?} {error}");
    }
    let notices = ["warning: Skipped absent.nak (an empty file)".to_owned()];
    let texts = vec!["absent=127.0.0.1:9001".to_owned()];
    let error = Upstreams::parse(&texts, &[], &bare, None, &notices).err().unwrap();
    assert!(
        error.ends_with("absent.nak in the served folder was skipped, an empty file"),
        "{error}"
    );
    let single = TempDir::create("upstream-single");
    let file = single.write("site.nak", &build_image(&PUBLISHER_KEY, None));
    let site = Catalog::load_file(&file, &publisher, &mut Vec::new()).unwrap();
    let texts = vec!["chat=127.0.0.1:9001".to_owned()];
    let error = Upstreams::parse(&texts, &[], &site, Some(&file), &[]).err().unwrap();
    assert!(
        error.contains("needs chat.nak in the served folder, and ")
            && error.ends_with("site.nak is served as the root app"),
        "{error}"
    );

    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let full = Catalog::load_folder(dir.path(), &publisher, &mut Vec::new()).unwrap();
    let upstreams = parse(&full, &["/api=127.0.0.1:9001", "hello=127.0.0.1:9001"]).unwrap();
    assert_eq!(upstreams.count_addresses(), 1);
    assert_eq!(upstreams.find("", "/api/feed"), Some(0));
    assert_eq!(upstreams.find("", "/feed"), None);
    assert_eq!(upstreams.find("hello", "/feed"), Some(1));
    assert_eq!(upstreams.validate_mounts(&Router::new()), Ok(()));
    let mounted = Router::new().app("hello", Router::new());
    assert!(
        upstreams
            .validate_mounts(&mounted)
            .err()
            .unwrap()
            .contains("the app 'hello' has a Router mount and an --upstream")
    );
    let routed = Router::new().query("/feed", |_| Ok(Reply::text("feed")));
    assert!(
        upstreams
            .validate_mounts(&routed)
            .err()
            .unwrap()
            .contains("the root app has a Router mount")
    );
    let unrelated = Router::new().app("other", Router::new());
    assert_eq!(upstreams.validate_mounts(&unrelated), Ok(()));
}

#[test]
fn a_forwarded_head_carries_the_gateway_pairs_after_the_pairs_of_the_client() {
    let client_meta = [&3u16.to_le_bytes()[..], &2u16.to_le_bytes(), b"key", b"vv"].concat();
    let mapped = IpAddr::V6(Ipv4Addr::new(192, 0, 2, 9).to_ipv6_mapped());
    let rows: [(IpAddr, bool, &[u8]); 3] = [
        (mapped, false, b"192.0.2.9"),
        (IpAddr::V6(Ipv6Addr::LOCALHOST), false, b"::1"),
        (IpAddr::V4(Ipv4Addr::LOCALHOST), true, b"127.0.0.1"),
    ];
    for (peer_ip, is_early, client_ip) in rows {
        let bytes = encode_request(&ForwardedHead {
            wire_op: WIRE_OP_QUERY,
            content_type: 3,
            path: "/api/feed?x=1",
            meta: &client_meta,
            body_len: 7,
            peer_ip,
            is_early,
        });
        let header = RequestHeader::from_le_bytes(bytes[..REQUEST_BYTES].try_into().unwrap());
        assert_eq!(validate_upstream_request_header(&header), Ok(()));
        assert_eq!(
            (header.slug_len, header.flags, header.content_type, header.body_len),
            (0, 0, 3, 7)
        );
        let path_end = REQUEST_BYTES + usize::from(header.path_len);
        assert_eq!(&bytes[REQUEST_BYTES..path_end], b"/api/feed?x=1");
        let meta = &bytes[path_end..];
        assert_eq!(meta.len(), usize::from(header.meta_len));
        let mut expected = client_meta.clone();
        expected.extend_from_slice(&13u16.to_le_bytes());
        expected.extend_from_slice(&(client_ip.len() as u16).to_le_bytes());
        expected.extend_from_slice(b"nak-client-ip");
        expected.extend_from_slice(client_ip);
        if is_early {
            expected.extend_from_slice(&[14, 0, 1, 0]);
            expected.extend_from_slice(b"nak-early-data1");
        }
        assert_eq!(meta, &expected[..], "{peer_ip}");
        assert_eq!(
            validate_meta_bytes(meta, MAX_UPSTREAM_META_PAIRS, false),
            Ok(2 + usize::from(is_early))
        );
    }

    let full_meta: Vec<u8> = (0..MAX_SQE_META_PAIRS)
        .flat_map(|_| [&1u16.to_le_bytes()[..], &123u16.to_le_bytes(), b"k", &[b'v'; 123]].concat())
        .collect();
    let widest = IpAddr::V6("ffff:ffff:ffff:ffff:ffff:ffff:ffff:fffe".parse().unwrap());
    let bytes = encode_request(&ForwardedHead {
        wire_op: WIRE_OP_STREAM,
        content_type: 0,
        path: "/",
        meta: &full_meta,
        body_len: 0,
        peer_ip: widest,
        is_early: true,
    });
    let meta = &bytes[REQUEST_BYTES + 1..];
    assert!(meta.len() - full_meta.len() <= 75, "{}", meta.len() - full_meta.len());
    assert!(meta.len() <= MAX_UPSTREAM_META_BYTES);
    assert_eq!(
        validate_meta_bytes(meta, MAX_UPSTREAM_META_PAIRS, false),
        Ok(MAX_UPSTREAM_META_PAIRS)
    );
}

#[test]
fn a_response_reads_its_head_then_its_body_to_the_hint_or_the_cap() {
    let head = |hint: u32| {
        ResponseHeader {
            outcome: OUTCOME_OK,
            reserved: 0,
            content_type: 0,
            code: 0,
            body_len_hint: hint,
        }
        .to_le_bytes()
    };
    let mut finite = ResponseReader::new(MAX_RESPONSE_BYTES);
    assert_eq!(finite.read_len(), RESPONSE_BYTES);
    assert!(finite.feed_head(&head(5)[..4]).is_none());
    assert_eq!(finite.read_len(), RESPONSE_BYTES - 4);
    assert!(matches!(finite.feed_head(&head(5)[4..]), Some(Ok(_))));
    assert_eq!(finite.read_len(), 6);
    assert!(matches!(
        finite.feed_body(3),
        BodyProgress::Chunk { len: 3, is_end: false }
    ));
    assert!(matches!(finite.feed_body(3), BodyProgress::PastEnd { len: 2 }));
    assert!(finite.is_body_done() && !finite.ends_on_eof());

    let mut capped = ResponseReader::new(MAX_RESPONSE_BYTES);
    assert!(matches!(capped.feed_head(&head(u32::MAX)), Some(Ok(_))));
    assert_eq!(capped.read_len(), MAX_READ_BYTES);
    let cap = MAX_RESPONSE_BYTES as usize;
    assert!(matches!(
        capped.feed_body(cap - 1),
        BodyProgress::Chunk { is_end: false, .. }
    ));
    assert_eq!(capped.read_len(), 2);
    assert!(matches!(capped.feed_body(1), BodyProgress::Chunk { .. }));
    assert_eq!(capped.read_len(), 1);
    assert!(matches!(capped.feed_body(1), BodyProgress::PastCap));

    let mut live = ResponseReader::new(MAX_RESPONSE_BYTES);
    assert!(matches!(live.feed_head(&head(u32::MAX)), Some(Ok(_))));
    live.lift_cap();
    assert!(matches!(live.feed_body(cap + 1), BodyProgress::Chunk { .. }));
    assert_eq!(live.read_len(), MAX_READ_BYTES);
    assert!(live.ends_on_eof());

    let mut reserved = head(0);
    reserved[1] = 1;
    assert!(matches!(
        ResponseReader::new(MAX_RESPONSE_BYTES).feed_head(&reserved),
        Some(Err(WireError::ReservedNotZero))
    ));
}
