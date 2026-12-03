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
// root of the server joined under the app, a target with `//`, a dot segment or a BiDi override that resolves, a relative
// target before the app answers, a target that carries a link key into the route, a web or mail target that misses the
// handler of the system, a page of the Host or a file path that resolves, and a Console line with the raw text of a target
// the parser refused.
#[test]
fn a_target_resolves_against_the_address_of_its_view() {
    let app = remote(&format!("nak://h:9000/showcase/list?tab=2&{KEY}#top"));
    let resolved = |current: &GuestAddress, slug: Option<&str>, target: &str| match resolve_target(
        current, slug, target,
    )? {
        ResolvedTarget::Nak(address) => Ok(address),
        ResolvedTarget::External(url) => Err(url),
    };
    let rows = [
        ("/gallery", format!("nak://h:9000/showcase/gallery?{KEY}")),
        ("/", format!("nak://h:9000/showcase?{KEY}")),
        ("?q=1", format!("nak://h:9000/showcase/list?q=1&{KEY}")),
        (
            "#cards",
            format!("nak://h:9000/showcase/list?tab=2&{KEY}#cards"),
        ),
        ("nak:/chat?x", format!("nak://h:9000/chat?x&{KEY}")),
        ("nak://other.org/doom", "nak://other.org/doom".to_owned()),
    ];
    for (target, expected) in rows {
        assert_eq!(
            resolved(&app, Some("showcase"), target),
            Ok(remote(&expected)),
            "{target}"
        );
    }
    assert_eq!(
        resolved(&remote("nak://h/a/b"), Some(""), "?q"),
        Ok(remote("nak://h/a/b?q"))
    );

    let local = file("/list?tab=2#top");
    assert_eq!(resolved(&local, None, "/gallery"), Ok(file("/gallery")));
    assert_eq!(
        resolved(&local, None, "#cards"),
        Ok(file("/list?tab=2#cards"))
    );
    assert_eq!(resolved(&local, None, "?q"), Ok(file("/list?q")));
    assert_eq!(resolved(&local, None, "nak://h/x"), Ok(remote("nak://h/x")));

    let carried_key = format!("?{KEY}");
    let refused = [
        (&app, Some("showcase"), carried_key.as_str()),
        (&app, Some("showcase"), "nak:/chat?nak-key=01"),
        (&app, Some("showcase"), "//evil.org/x"),
        (&app, Some("showcase"), "/a/../admin"),
        (&app, Some("showcase"), "/a\u{202E}b"),
        (&app, Some("showcase"), "nak:/./doom"),
        (&app, None, "/gallery"),
        (&app, Some("showcase"), "about:home"),
        (&app, Some("showcase"), "C:\\x.nak"),
        (&app, Some("showcase"), "showcase.nak"),
        (&local, None, "nak:/chat"),
        (&local, None, "/a//b"),
    ];
    for (current, slug, target) in refused {
        assert!(resolve_target(current, slug, target).is_err(), "{target}");
    }
    for (current, target, expected) in [
        (&app, "HTTPS://Example.org/a", "https://example.org/a"),
        (&local, "mailto:a@b.org", "mailto:a@b.org"),
    ] {
        assert_eq!(
            resolve_target(current, None, target),
            Ok(ResolvedTarget::External(expected.to_owned()))
        );
    }
    let line = resolve_target(&app, Some("showcase"), "/a\u{202E}b").unwrap_err();
    assert!(line.contains("\"/a\u{FFFD}b\""), "{line}");
    let line = resolve_target(&app, Some("showcase"), "nak://h:0\u{202E}/x").unwrap_err();
    assert!(!line.contains('\u{202E}'), "{line}");
}
