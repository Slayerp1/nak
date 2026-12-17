use super::*;

// Catches a web address that reaches the handler of the system with a user name, a quote, a space, an angle bracket, a
// byte past ASCII or a stray % unescaped, the default port of its scheme kept or the one of the other scheme dropped, a
// port out of range or a zone accepted, an IPv6 literal without its brackets, an uppercase host that a handler compares
// as another host, an http address that turns into https, a target that passes the route limit once escaped, and a web
// scheme without its two slashes refused with the reason of another scheme.
#[test]
fn a_web_target_is_rebuilt_with_its_unsafe_bytes_escaped_and_its_bad_hosts_refused() {
    let rows = [
        ("https://Example.ORG", "https://example.org/"),
        ("HTTPS://example.org:443/a", "https://example.org/a"),
        ("https://example.org:8443?q=1#top", "https://example.org:8443/?q=1#top"),
        ("https://example.org:80/", "https://example.org:80/"),
        ("HTTP://Example.org:80/a b", "http://example.org/a%20b"),
        ("http://example.org:443", "http://example.org:443/"),
        (
            "https://example.org/a b\"c'd<e>\u{e9}",
            "https://example.org/a%20b%22c%27d%3Ce%3E%C3%A9",
        ),
        ("https://example.org/100%/%41%4", "https://example.org/100%25/%41%254"),
        ("https://[2001:db8::1]:8080/x", "https://[2001:db8::1]:8080/x"),
        (
            "https://example.org/a\\b`{}|^",
            "https://example.org/a%5Cb%60%7B%7D%7C%5E",
        ),
    ];
    for (target, expected) in rows {
        assert_eq!(parse_external_target(target).as_deref(), Ok(expected), "{target}");
    }
    let refused = [
        "https://user@example.org/",
        "https://user:secret@example.org/",
        "http://user@example.org/",
        "https://example.org:0/",
        "https://example.org:65536/",
        "https://[fe80::1%25eth0]/",
        "https://exa mple.org/",
        "ftp://example.org/",
    ];
    for target in refused {
        assert!(parse_external_target(target).is_err(), "{target}");
    }
    let spaced = format!("https://example.org/{}", " ".repeat(MAX_ROUTE_BYTES / 2));
    assert!(parse_external_target(&spaced).is_err());
    for (target, scheme) in [("https:example.org", "https:"), ("http:/example.org", "http:")] {
        assert_eq!(
            parse_external_target(target),
            Err(format!("does not hold the two slashes after {scheme}"))
        );
    }
}

// Catches a mail address that passes an attachment, a second subject or an unknown field to the mail client, a
// recipient that a launcher reads as an option, a ? or a & inside a recipient that adds a field, a decoded line break
// that reaches a header, a cc or a bcc that skips the check of a recipient, and an apostrophe left for a shell.
#[test]
fn a_mail_target_keeps_four_fields_and_checks_every_recipient_after_decoding() {
    let rows = [
        ("mailto:a@b.org", "mailto:a@b.org"),
        ("MAILTO:o'brien@Example.org", "mailto:o%27brien@example.org"),
        ("mailto:a%3Fb%26c@b.org", "mailto:a%3Fb%26c@b.org"),
        (
            "mailto:a@b.org,c@d.org?Subject=Hi%0Athere&body=x%20y&cc=e@f.org&bcc=g@h.org",
            "mailto:a@b.org,c@d.org?subject=Hi%0Athere&body=x%20y&cc=e@f.org&bcc=g@h.org",
        ),
        ("mailto:a@b.org?subject=caf\u{e9}", "mailto:a@b.org?subject=caf%C3%A9"),
    ];
    for (target, expected) in rows {
        assert_eq!(parse_external_target(target).as_deref(), Ok(expected), "{target}");
    }
    let refused = [
        "mailto:a@b.org?attach=/etc/passwd",
        "mailto:a@b.org?subject=a&subject=b",
        "mailto:a@b.org?Subject=a&subject=b",
        "mailto:-a@b.org",
        "mailto:%2Da@b.org",
        "mailto:a%0D%0Ab@b.org",
        "mailto:a@b.org,",
        "mailto:a@b.org?cc=",
        "mailto:a@b.org?cc=-x@y.org",
        "mailto:a@b.org?bcc=x",
        "mailto:a@b.org#x",
        "mailto:",
        "mailto:?subject=x",
        "mailto:\"a\"@b.org",
        "mailto:a@b..org",
        "mailto:a@b.org?subject",
        "mailto:a@b.org?subject=%00",
        "mailto:a@b.org?subject=%FF",
    ];
    for target in refused {
        assert!(parse_external_target(target).is_err(), "{target}");
    }
}
