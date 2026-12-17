use std::path::PathBuf;

use super::*;
use crate::net::RemoteAddress;

// Catches an address preview that drops a part out of the order of the steps, that cuts the path before the query and
// the fragment, and a width at which a longer form of the address preview fits and a shorter one shows.
#[test]
fn a_long_address_loses_its_query_its_fragment_then_its_path_from_the_middle() {
    let parts = parts_of("nak://wiki.org/docs/graphics/vulkan/sync?tab=2#barriers");
    let steps = [
        "nak://wiki.org/docs/graphics/vulkan/sync?tab=2#barriers",
        "nak://wiki.org/docs/graphics/vulkan/sync?...#barriers",
        "nak://wiki.org/docs/graphics/vulkan/sync?...#...",
        "nak://wiki.org/docs/.../vulkan/sync?...#...",
        "nak://wiki.org/docs/.../sync?...#...",
        "nak://wiki.org/.../sync?...#...",
        "nak://wiki.org/...",
        "nak://...org/...",
        "nak://...g/...",
    ];
    for expected in steps {
        assert_eq!(format_in_chars(&parts, expected.chars().count()), expected);
    }
    assert_eq!(format_in_chars(&parts, 1), "nak://...g/...");
}

// Catches a padded query that pushes the path out of sight, a short query or fragment swapped for a wider `...`, a mail
// address that cuts its recipients before its query or cuts characters of the last recipient while the whole recipient
// fits, and a cut that leaves half of a %XX escape on screen.
#[test]
fn the_query_goes_first_and_a_short_one_stays() {
    let padded = format!("https://shop.org/cart/checkout?{}", "x".repeat(3000));
    assert_eq!(
        format_in_chars(&parts_of(&padded), 40),
        "https://shop.org/cart/checkout?..."
    );
    let short = parts_of("https://shop.org/cart/checkout/now?ab#xyz1");
    assert_eq!(format_in_chars(&short, 41), "https://shop.org/cart/checkout/now?ab#...");
    assert_eq!(format_in_chars(&short, 37), "https://shop.org/cart/.../now?ab#...");
    let mail = parts_of("mailto:a@b.org,c@d.org,e@f.org?subject=Hello");
    assert_eq!(format_in_chars(&mail, 34), "mailto:a@b.org,c@d.org,e@f.org?...");
    assert_eq!(format_in_chars(&mail, 30), "mailto:a@b.org,...,e@f.org?...");
    assert_eq!(format_in_chars(&mail, 22), "mailto:...e@f.org?...");
    assert_eq!(format_in_chars(&mail, 20), "mailto:...@f.org?...");
    assert_eq!(format_in_chars(&parts_of("mailto:a@b.org"), 14), "mailto:a@b.org");
    assert_eq!(
        format_in_chars(&parts_of("mailto:xo%27brien@x.org"), 22),
        "mailto:...brien@x.org"
    );
}

// Catches an http address whose preview shows https or loses the start of its host
#[test]
fn an_http_address_shows_its_scheme_and_its_whole_host() {
    let parts = parts_of("http://example.org:8080/a?long-query");
    assert_eq!(format_in_chars(&parts, 80), "http://example.org:8080/a?long-query");
    assert_eq!(format_in_chars(&parts, 29), "http://example.org:8080/a?...");
}

// Catches a step that makes the text wider, a short tail of /b turned into /..., whose wider text the steps after it
// measure, so the host loses more labels than the width needs.
#[test]
fn a_step_that_widens_the_text_stays_out() {
    let parts = parts_of("https://wwww.example.org/b");
    for max_w in [24, 25] {
        assert_eq!(format_in_chars(&parts, max_w), "https://...example.org/b");
    }
}

// Catches a path that ends in / whose empty last segment takes the place of the last segment, so the middle step hides
// the segment that names the page and a single folder takes the step of the first segment.
#[test]
fn a_path_that_ends_in_a_slash_keeps_its_last_segment() {
    let parts = parts_of("https://doc.rust-lang.org/std/collections/hash_map/");
    assert_eq!(
        format_in_chars(&parts, 43),
        "https://doc.rust-lang.org/std/.../hash_map/"
    );
    assert_eq!(format_in_chars(&parts, 40), "https://doc.rust-lang.org/.../hash_map/");
    assert_eq!(
        format_in_chars(&parts_of("https://example.org/docs/"), 24),
        "https://example.org/..."
    );
}

// Catches a host that loses its right end or its port before its left labels, a single long label cut at its right, and
// an IPv6 literal that loses its port.
#[test]
fn a_host_keeps_its_right_end_and_its_port_at_every_width() {
    let labels = ["a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61)];
    let long_host = format!("nak://{}:9000/app/page", labels.join("."));
    assert_eq!(labels.join(".").len(), 253);
    let parts = parts_of(&long_host);
    for max_w in [20, 40, 80, 120] {
        let preview = format_in_chars(&parts, max_w);
        assert!(preview.chars().count() <= max_w, "{preview}");
        assert!(preview.ends_with("d:9000/..."), "{preview}");
        assert!(preview.starts_with("nak://..."), "{preview}");
    }
    let single = format!("https://{}z/docs/a", "q".repeat(62));
    let preview = format_in_chars(&parts_of(&single), 24);
    assert_eq!(preview, format!("https://...{}z/...", "q".repeat(8)));
    let literal = format_in_chars(&parts_of("nak://[2001:db8::1]:9000/a/b/c"), 20);
    assert_eq!(literal, "nak://...1]:9000/...");
}

// Catches a local file that cuts its name before its folders, a name that loses a character while the whole name fits
// without its separator, and a % of a file name read as an escape.
#[test]
fn a_local_file_loses_its_folders_before_its_name() {
    let target = ResolvedTarget::Nak(GuestAddress::File {
        path: PathBuf::from("D:\\guests\\very\\deep\\showcase.nak"),
        route: "/gallery".to_owned(),
    });
    let parts = AddressParts::from_target(&target);
    assert_eq!(
        format_in_chars(&parts, 100),
        "D:\\guests\\very\\deep\\showcase.nak/gallery"
    );
    assert_eq!(format_in_chars(&parts, 36), "D:\\guests\\very\\deep\\showcase.nak/...");
    assert_eq!(format_in_chars(&parts, 24), "...\\showcase.nak/...");
    assert_eq!(format_in_chars(&parts, 19), "...showcase.nak/...");
    assert_eq!(format_in_chars(&parts, 10), "...nak/...");
    let percent_file = ResolvedTarget::Nak(GuestAddress::File {
        path: PathBuf::from("D:\\guests\\100%pure.nak"),
        route: "/".to_owned(),
    });
    let parts = AddressParts::from_target(&percent_file);
    assert_eq!(format_in_chars(&parts, 11), "...pure.nak");
}

// Catches a document whose preview shows a character that turns the text around, a line end or a NUL, so it reads as
// another file
#[test]
fn a_document_with_hidden_characters_in_its_name_shows_them_escaped() {
    let target = ResolvedTarget::Nak(GuestAddress::Document {
        folder: "notes".into(),
        route: "/a%E2%80%AEdm.exe%0Ab%00%20c.md#top".to_owned(),
    });
    let shown = format!("notes{}a%E2%80%AEdm.exe%0Ab%00 c.md#top", std::path::MAIN_SEPARATOR);
    assert_eq!(format_in_chars(&AddressParts::from_target(&target), 200), shown);
}

// Catches a bundle whose preview shows a file or server head it does not have, and an empty preview for its root
// route
#[test]
fn a_bundle_shows_only_its_route() {
    let preview = |route: &str, max_w: usize| {
        let target = ResolvedTarget::Nak(GuestAddress::Bundle {
            route: route.to_owned(),
        });
        format_in_chars(&AddressParts::from_target(&target), max_w)
    };
    assert_eq!(preview("/", 100), "/");
    assert_eq!(preview("/", 1), "/");
    assert_eq!(
        preview("/gallery/photos/deep?tab=2#top", 100),
        "/gallery/photos/deep?tab=2#top"
    );
}

fn parts_of(text: &str) -> AddressParts {
    let target = match text.strip_prefix("nak") {
        Some(_) => ResolvedTarget::Nak(GuestAddress::Remote(RemoteAddress::parse(text).unwrap())),
        None => ResolvedTarget::External(text.to_owned()),
    };
    AddressParts::from_target(&target)
}

fn format_in_chars(parts: &AddressParts, max_w: usize) -> String {
    parts.format_address_preview(max_w as i32, |text| text.chars().count() as i32)
}
