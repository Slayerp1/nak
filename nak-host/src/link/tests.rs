use std::path::PathBuf;

use super::*;

const KEY: &str = "nak-key=0101010101010101010101010101010101010101010101010101010101010101";

fn remote(text: &str) -> GuestAddress {
    GuestAddress::Remote(RemoteAddress::parse(text).unwrap())
}

fn file(route: &str) -> GuestAddress {
    GuestAddress::File {
        path: PathBuf::from("showcase.nak"),
        route: route.to_owned(),
    }
}

// Catches a relative target that loses the host, the port, the link key, the path or the query it keeps, a path from the
// root of the server joined under the app, a target with `//`, a dot segment or a BiDi override that resolves, a target
// that carries a link key into the route, a web or mail target that misses the handler of the system, a page of the Host
// or a file path that resolves, and a Console line with the raw text of a target the parser refused.
#[test]
fn a_target_resolves_against_the_address_of_its_view() {
    let app = remote(&format!("nak://h:9000/showcase/list?tab=2&{KEY}#top"));
    let resolved =
        |current: &GuestAddress, slug: &str, target: &str| match resolve_target(Some((current, slug)), target)? {
            ResolvedTarget::Nak(address) => Ok(address),
            ResolvedTarget::External(url) => Err(url),
        };
    let rows = [
        ("/gallery", format!("nak://h:9000/showcase/gallery?{KEY}")),
        ("/", format!("nak://h:9000/showcase?{KEY}")),
        ("?q=1", format!("nak://h:9000/showcase/list?q=1&{KEY}")),
        ("#cards", format!("nak://h:9000/showcase/list?tab=2&{KEY}#cards")),
        ("nak:/chat?x", format!("nak://h:9000/chat?x&{KEY}")),
        ("nak://other.org/doom", "nak://other.org/doom".to_owned()),
    ];
    for (target, expected) in rows {
        assert_eq!(resolved(&app, "showcase", target), Ok(remote(&expected)), "{target}");
    }
    assert_eq!(resolved(&remote("nak://h/a/b"), "", "?q"), Ok(remote("nak://h/a/b?q")));

    let local = file("/list?tab=2#top");
    assert_eq!(resolved(&local, "", "/gallery"), Ok(file("/gallery")));
    assert_eq!(resolved(&local, "", "#cards"), Ok(file("/list?tab=2#cards")));
    assert_eq!(resolved(&local, "", "?q"), Ok(file("/list?q")));
    assert_eq!(resolved(&local, "", "nak://h/x"), Ok(remote("nak://h/x")));

    let path = PathBuf::from("site");
    let folder = GuestAddress::folder(path.clone());
    let in_folder = folder.with_folder_route("", "/demo/readme.md").unwrap();
    assert_eq!(resolved(&folder, "", "nak:/demo/readme.md"), Ok(in_folder));
    let route = "/notes.md".to_owned();
    let document = GuestAddress::Document { folder: path, route };
    assert_eq!(resolved(&folder, "", "nak:/notes.md"), Ok(document));

    let carried_key = format!("?{KEY}");
    let in_app = Some((&app, "showcase"));
    let in_file = Some((&local, ""));
    let refused = [
        (in_app, carried_key.as_str()),
        (in_app, "nak:/chat?nak-key=01"),
        (in_app, "//evil.org/x"),
        (in_app, "/a/../admin"),
        (in_app, "/a\u{202E}b"),
        (in_app, "nak:/./doom"),
        (in_app, "about:home"),
        (in_app, "C:\\x.nak"),
        (in_app, "showcase.nak"),
        (in_file, "nak:/chat"),
        (in_file, "/a//b"),
    ];
    for (base, target) in refused {
        assert!(resolve_target(base, target).is_err(), "{target}");
    }
    for (base, target, expected) in [
        (in_app, "HTTPS://Example.org/a", "https://example.org/a"),
        (in_file, "mailto:a@b.org", "mailto:a@b.org"),
    ] {
        assert_eq!(
            resolve_target(base, target),
            Ok(ResolvedTarget::External(expected.to_owned()))
        );
    }
    let line = resolve_target(in_app, "/a\u{202E}b").unwrap_err();
    assert!(line.contains("\"/a\u{FFFD}b\""), "{line}");
    let line = resolve_target(in_app, "nak://h:0\u{202E}/x").unwrap_err();
    assert!(!line.contains('\u{202E}'), "{line}");
}

// Catches a page of the Host whose rows cannot open a whole address, or that resolves a route or a path of a server
// against an app it does not hold
#[test]
fn a_page_without_an_app_resolves_whole_addresses_and_refuses_the_others() {
    assert_eq!(
        resolve_target(None, "nak://h:9000/doom"),
        Ok(ResolvedTarget::Nak(remote("nak://h:9000/doom")))
    );
    assert_eq!(
        resolve_target(None, "https://example.org/a"),
        Ok(ResolvedTarget::External("https://example.org/a".to_owned()))
    );
    for target in ["/gallery", "?q", "#top", "nak:/chat"] {
        assert!(resolve_target(None, target).is_err(), "{target}");
    }
}

// Catches a link of a bundle that loses the route, the query or the fragment it keeps, a whole address joined under the
// bundle, and a path of a server or a route with `//` or a dot segment that resolves
#[test]
fn a_target_resolves_against_the_route_of_a_bundle() {
    let bundle = |route: &str| GuestAddress::Bundle {
        route: route.to_owned(),
    };
    let current = bundle("/list?tab=2#top");
    let base = Some((&current, ""));
    for (target, route) in [
        ("/gallery", "/gallery"),
        ("#cards", "/list?tab=2#cards"),
        ("?q", "/list?q"),
        ("/", "/"),
    ] {
        assert_eq!(
            resolve_target(base, target),
            Ok(ResolvedTarget::Nak(bundle(route))),
            "{target}"
        );
    }
    assert_eq!(
        resolve_target(base, "nak://h/x"),
        Ok(ResolvedTarget::Nak(remote("nak://h/x")))
    );
    let server_path = resolve_target(base, "nak:/chat").unwrap_err();
    assert!(server_path.contains("a bundled app does not have one"), "{server_path}");
    for target in ["/a//b", "/a/../admin"] {
        assert!(resolve_target(base, target).is_err(), "{target}");
    }
    let parts = RouteParts {
        path: "/photos",
        query: Some("page=3"),
        fragment: None,
    };
    assert_eq!(resolve_route((&current, ""), parts), Some(bundle("/photos?page=3")));
}
