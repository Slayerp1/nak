use nak_abi::ABI_VERSION;
use nak_abi::nak_file::{NakHeader, SIGNED_HEADER_BYTES};
use nak_pack::derive_pubkey;

use super::*;
use crate::net::test_support::build_catalog_body;
use crate::sandbox::test_support::{TEST_KEY, build_listed_image, build_rotated_key, rotate_image};

const OTHER_KEY: [u8; 32] = [0x27; 32];

// Catches a page whose rows lose their order, their texts or their sizes on the way from the body
#[test]
fn a_catalog_gives_a_row_per_app_in_slug_order_with_its_texts_and_size() {
    let chat = build_listed_image(&TEST_KEY, 1, "Chat", "Talk with the people of a server");
    let doom = build_listed_image(&TEST_KEY, 2, "DOOM", "");
    let notes = build_listed_image(&TEST_KEY, 3, "Notes", "Plain notes");
    let body = build_catalog_body(&[("chat", &chat), ("doom", &doom), ("notes", &notes)]);
    let apps = verify_catalog(&body, build_publisher()).unwrap().apps;
    let rows: Vec<_> = (apps.iter())
        .map(|app| {
            (
                app.slug.as_str(),
                app.title.as_str(),
                app.description.as_str(),
                app.size,
            )
        })
        .collect();
    let expected = [
        ("chat", "Chat", "Talk with the people of a server", chat.len() as u32),
        ("doom", "DOOM", "", doom.len() as u32),
        ("notes", "Notes", "Plain notes", notes.len() as u32),
    ];
    assert_eq!(rows, expected);
    assert_eq!(apps[0].search_key, "chat\nchat\ntalk with the people of a server");
}

// Catches a catalog that lists an app another key or another key chain signed, an app whose signature fails, or a root
// app
#[test]
fn a_catalog_with_one_bad_entry_fails_the_whole_load() {
    let good = build_listed_image(&TEST_KEY, 1, "Chat", "");
    let foreign = build_listed_image(&OTHER_KEY, 2, "Other", "");
    let mut flipped = build_listed_image(&TEST_KEY, 3, "Flipped", "");
    flipped[SIGNED_HEADER_BYTES] ^= 1;
    let root = build_listed_image(&TEST_KEY, 4, "Root", "");
    let rotated = rotate_image(&build_listed_image(&TEST_KEY, 5, "Rotated", ""), &build_rotated_key(1));
    let bodies = [
        (
            "a key chain the connection does not carry",
            build_catalog_body(&[("chat", &good), ("rotated", &rotated)]),
        ),
        (
            "another key",
            build_catalog_body(&[("chat", &good), ("other", &foreign)]),
        ),
        (
            "a flipped signature",
            build_catalog_body(&[("chat", &good), ("flip", &flipped)]),
        ),
        ("a root app", build_catalog_body(&[("", &root), ("chat", &good)])),
    ];
    for (name, body) in bodies {
        assert!(
            matches!(verify_catalog(&body, build_publisher()), Err(LoadError::Protocol(_))),
            "{name}"
        );
    }
}

// Catches an app of a newer ABI that fails the whole catalog or goes uncounted, and a root app of a newer ABI that gets
// past the refusal of a root app
#[test]
fn a_catalog_counts_the_apps_of_a_newer_abi_and_refuses_one_at_the_root() {
    let good = build_listed_image(&TEST_KEY, 1, "Chat", "");
    let mut newer = build_listed_image(&TEST_KEY, 2, "Newer", "");
    let abi_at = std::mem::offset_of!(NakHeader, abi_version);
    newer[abi_at..abi_at + 2].copy_from_slice(&(ABI_VERSION + 1).to_le_bytes());
    let body = build_catalog_body(&[("chat", &good), ("next", &newer)]);
    let catalog = verify_catalog(&body, build_publisher()).unwrap();
    let slugs: Vec<_> = catalog.apps.iter().map(|app| app.slug.as_str()).collect();
    assert_eq!((slugs, catalog.hidden_apps), (vec!["chat"], 1));
    let body = build_catalog_body(&[("", &newer), ("chat", &good)]);
    assert!(matches!(
        verify_catalog(&body, build_publisher()),
        Err(LoadError::Protocol(_))
    ));
}

fn build_publisher() -> PublisherChain {
    PublisherChain::from_chain(derive_pubkey(&TEST_KEY), None)
}
