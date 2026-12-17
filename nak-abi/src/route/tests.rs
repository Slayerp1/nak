extern crate std;

use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

use super::*;

#[test]
fn a_route_splits_at_its_first_hash_then_at_the_first_question_mark_before_it_and_joins_back() {
    let rows = [
        ("/", "/", None, None),
        ("/a?b", "/a", Some("b"), None),
        ("/a#b", "/a", None, Some("b")),
        ("/a?b#c", "/a", Some("b"), Some("c")),
        ("/a#b?c", "/a", None, Some("b?c")),
        ("?q", "", Some("q"), None),
        ("#f", "", None, Some("f")),
        ("/a?#", "/a", Some(""), Some("")),
    ];
    for (route, path, query, fragment) in rows {
        let parts = split_route(route);
        assert_eq!(parts, RouteParts { path, query, fragment }, "{route}");
        assert_eq!(parts.to_string(), route);
    }
}

#[test]
fn a_slug_strips_only_when_it_heads_the_path_and_the_root_app_takes_every_path() {
    let rows = [
        ("/doom", "doom", Some("/")),
        ("/doom/level", "doom", Some("/level")),
        ("/doom/", "doom", Some("/")),
        ("/doomed", "doom", None),
        ("/", "doom", None),
        ("/x/y", "", Some("/x/y")),
        ("", "", Some("/")),
    ];
    for (path, slug, expected) in rows {
        assert_eq!(strip_slug(path, slug), expected, "{path} with the slug {slug:?}");
    }
}

#[test]
fn the_path_of_an_app_route_joins_the_slug_and_the_route_and_the_root_app_takes_the_route() {
    let rows = [
        ("doom", "/", "/doom"),
        ("doom", "/?x=1", "/doom?x=1"),
        ("doom", "/#top", "/doom#top"),
        ("doom", "/level?x=1", "/doom/level?x=1"),
        ("", "/a/b", "/a/b"),
    ];
    for (slug, route, expected) in rows {
        let mut path = String::new();
        write_app_route(&mut path, slug, route).unwrap();
        assert_eq!(path, expected, "{slug:?} at {route}");
        let stripped = strip_slug(split_route(&path).path, slug).unwrap();
        assert_eq!(split_route(route).path, stripped, "{slug:?} at {route}");
    }
}

#[test]
fn a_link_target_sorts_by_its_start_with_two_slashes_before_one() {
    let rows = [
        ("/a", LinkKind::Route(split_route("/a"))),
        ("?q", LinkKind::Route(split_route("?q"))),
        ("#f", LinkKind::Route(split_route("#f"))),
        ("nak:/chat?x", LinkKind::App(split_route("/chat?x"))),
        ("NAK:/chat", LinkKind::App(split_route("/chat"))),
        ("nak://h/x", LinkKind::Remote("nak://h/x")),
        ("Nak://h", LinkKind::Remote("Nak://h")),
        ("nak:chat", LinkKind::Other),
        ("https://x", LinkKind::Other),
        ("mailto:a@b", LinkKind::Other),
        ("about:x", LinkKind::Other),
    ];
    for (target, expected) in rows {
        assert_eq!(classify_link_target(target), expected, "{target}");
    }
}

#[test]
fn a_route_check_refuses_length_characters_dot_or_empty_segments_and_separators_of_the_path_only() {
    let path = ["/", &"p".repeat(MAX_ROUTE_BYTES - 7)].concat();
    let at_limit = RouteParts {
        path: &path,
        query: Some("qq"),
        fragment: Some("ff"),
    };
    assert_eq!(at_limit.validate(), Ok(()));
    let over_limit = RouteParts {
        fragment: Some("fff"),
        ..at_limit
    };
    assert_eq!(over_limit.validate(), Err(RouteError::TooLong));

    let rows = [
        ("/a#b\u{7}", Err(RouteError::Character('\u{7}'))),
        ("/a?b\u{202E}c", Err(RouteError::Character('\u{202E}'))),
        ("/a\u{A0}b", Err(RouteError::Character('\u{A0}'))),
        ("/a/../b", Err(RouteError::DotSegment)),
        ("/./a", Err(RouteError::DotSegment)),
        ("/a/.", Err(RouteError::DotSegment)),
        ("/%2e/doom", Err(RouteError::DotSegment)),
        ("/%2E%2E/admin", Err(RouteError::DotSegment)),
        ("/a/.%2e/b", Err(RouteError::DotSegment)),
        ("/a/%2e./b", Err(RouteError::DotSegment)),
        ("/a//b", Err(RouteError::EmptySegment)),
        ("/api/..\\admin", Err(RouteError::Separator)),
        ("/api/..%2fadmin", Err(RouteError::Separator)),
        ("/api/..%2Fadmin", Err(RouteError::Separator)),
        ("/api/..%5cadmin", Err(RouteError::Separator)),
        ("/api/%5C", Err(RouteError::Separator)),
        ("/search?q=a%2fb\\c#x%5c", Ok(())),
        ("/a%2", Ok(())),
        ("/v0.1", Ok(())),
        ("/v%2e1", Ok(())),
        ("/%2e%2ex", Ok(())),
        ("/.well-known", Ok(())),
        ("/doom/", Ok(())),
        ("/a?x=./..//y#./..//z", Ok(())),
    ];
    for (route, expected) in rows {
        assert_eq!(split_route(route).validate(), expected, "{route:?}");
    }
}

#[test]
fn a_query_splits_on_ampersands_and_its_escapes_decode_with_a_stray_percent_kept() {
    let pairs: Vec<(&str, &str)> = split_query_params("q=a%20b&&flag&x=1=2").collect();
    assert_eq!(pairs, [("q", "a%20b"), ("flag", ""), ("x", "1=2")]);
    let mut out = [0u8; 16];
    assert_eq!(decode_percent("a%20b%2", &mut out), Some(&b"a b%2"[..]));
    assert_eq!(decode_percent("%e2%9C%93%zz", &mut out), Some("\u{2713}%zz".as_bytes()));
    assert_eq!(decode_percent("longer-than-four", &mut [0; 4]), None);
}

// Catches a search text whose space reads back as a plus, or whose & = # ? + adds a parameter or cuts the query
#[test]
fn a_percent_encoded_text_keeps_the_unreserved_bytes_and_decodes_back_to_its_bytes() {
    let unreserved = "ABCXYZabcxyz0189-._~";
    let rows = [
        ("rust lifetimes", "rust%20lifetimes"),
        ("a&b=c#d?e+f", "a%26b%3Dc%23d%3Fe%2Bf"),
        ("\u{3b5}\u{3bb}", "%CE%B5%CE%BB"),
        (unreserved, unreserved),
    ];
    for (text, expected) in rows {
        let mut encoded = String::new();
        write_percent_encoded(&mut encoded, text.as_bytes()).unwrap();
        assert_eq!(encoded, expected, "{text}");
        let mut out = vec![0; encoded.len()];
        assert_eq!(decode_percent(&encoded, &mut out), Some(text.as_bytes()), "{text}");
    }
}

// Catches a name of a file whose route fails its checks or names another file, through a space, a `%`, a `?`, a `#` or a
// character that changes the direction of a text, and Greek letters that turn into escapes
#[test]
fn the_path_of_a_file_passes_as_a_route_and_decodes_back_to_itself() {
    let rows = [
        ("/docs/my notes.md", "/docs/my%20notes.md"),
        ("/100%25.md", "/100%2525.md"),
        ("/what?#1.md", "/what%3F%231.md"),
        ("/a\u{202E}b\u{A0}.md", "/a%E2%80%AEb%C2%A0.md"),
        ("/\u{3b5}.md", "/\u{3b5}.md"),
    ];
    for (path, expected) in rows {
        let mut route = String::new();
        write_encoded_file_path(&mut route, path).unwrap();
        assert_eq!(route, expected, "{path}");
        let parts = split_route(&route);
        assert!(parts.validate().is_ok() && parts.path == route, "{path}");
        let mut out = vec![0; route.len()];
        assert_eq!(decode_percent(&route, &mut out), Some(path.as_bytes()), "{path}");
    }
}
