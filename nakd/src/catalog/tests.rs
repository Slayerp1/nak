use std::path::Path;

use sha2::{Digest, Sha256};

use nak_abi::nak_file::NakHeader;
use nak_abi::rotation::PublisherIdentity;
use nak_abi::wire::{CatalogItem, parse_catalog};
use nak_pack::asset_index::{AssetEntry, encode_asset_index};
use nak_pack::derive_pubkey;

use super::*;
use crate::test_support::{
    PUBLISHER_KEY, SYMBOL_TABLE, TempDir, build_image, build_image_with_assets, build_image_with_symbols,
    build_large_image,
};

#[test]
fn the_catalog_of_a_folder_lists_the_root_app_first_and_the_slugs_in_order() {
    let dir = TempDir::create("catalog");
    let images = [
        ("index", build_image(&PUBLISHER_KEY, Some("Home"))),
        ("zeta", build_image(&PUBLISHER_KEY, None)),
        ("alpha", build_image(&PUBLISHER_KEY, Some("Alpha"))),
    ];
    for (stem, image) in &images {
        dir.write(&format!("{stem}.nak"), image);
    }
    let mut broken = build_image(&PUBLISHER_KEY, None);
    broken[size_of::<NakHeader>()] ^= 1;
    dir.write("broken.nak", &broken);
    let viewer_seed = include_bytes!("../../../nak-pack/viewer/viewer.seed");
    dir.write("viewer.nak", &build_image(viewer_seed, Some("Viewer")));
    dir.write("Upper.nak", &images[1].1);
    dir.write("notes.txt", &images[1].1);
    #[cfg(unix)]
    dir.write("aux.nak", &images[1].1);
    let mut notices = Vec::new();
    let catalog = Catalog::load_folder(
        dir.path(),
        &PublisherIdentity::unrotated(derive_pubkey(&PUBLISHER_KEY)),
        &mut notices,
    )
    .unwrap();

    let view = parse_catalog(catalog.body()).unwrap();
    let entries: Vec<_> = (view.entries())
        .map(|item| {
            let CatalogItem::Readable(entry) = item else {
                panic!("nakd lists {}, which it cannot read", item.slug());
            };
            entry
        })
        .collect();
    let slugs: Vec<&str> = entries.iter().map(|entry| entry.slug).collect();
    assert_eq!(slugs, ["", "alpha", "zeta"]);
    assert_eq!(view.peers().count(), 0);
    for (entry, stem) in entries.iter().zip(["index", "alpha", "zeta"]) {
        let image = &images.iter().find(|(name, _)| *name == stem).unwrap().1;
        let payload = &image[size_of::<NakHeader>()..size_of::<NakHeader>() + 4];
        assert_eq!(entry.payload_hash, <[u8; 32]>::from(Sha256::digest(payload)), "{stem}");
        assert_eq!(entry.image_size() as usize, image.len(), "{stem}");
    }
    assert_eq!(entries[0].title, Some("Home"));
    let expected_notices = if cfg!(unix) { 4 } else { 3 };
    assert_eq!(notices.len(), expected_notices, "{notices:?}");
    assert!(notices.iter().any(|notice| notice.starts_with("Skipped broken.nak")));
    assert!(notices.iter().any(|notice| notice.starts_with("Skipped Upper.nak")));
    assert!(notices.iter().any(|notice| notice.starts_with("Skipped viewer.nak")));
    #[cfg(unix)]
    assert!(notices.iter().any(|notice| notice.starts_with("Skipped aux.nak")));
}

#[test]
fn a_path_opens_the_app_of_its_first_segment_then_the_root_app() {
    let with_root = TempDir::create("route-root");
    let without_root = TempDir::create("route-bare");
    for dir in [&with_root, &without_root] {
        dir.write("hello.nak", &build_image(&PUBLISHER_KEY, Some("hello")));
    }
    with_root.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let publisher = PublisherIdentity::unrotated(derive_pubkey(&PUBLISHER_KEY));
    let load = |dir: &TempDir| Catalog::load_folder(dir.path(), &publisher, &mut Vec::new()).unwrap();
    let (rooted, bare) = (load(&with_root), load(&without_root));
    let read = |catalog: &Catalog, path: &str| match catalog.classify_path(path) {
        Route::App(app) => format!("app {:?}", app.slug),
        Route::Catalog => "catalog".to_owned(),
        Route::NotFound => "not found".to_owned(),
    };
    for (path, with, without) in [
        ("/hello", "app \"hello\"", "app \"hello\""),
        ("/hello/page?x=1", "app \"hello\"", "app \"hello\""),
        ("/hello?a=/b", "app \"hello\"", "app \"hello\""),
        ("/hello.nak", "app \"\"", "not found"),
        ("/hellofoo", "app \"\"", "not found"),
        ("//hello", "app \"\"", "not found"),
        ("/", "app \"\"", "catalog"),
        ("/?hello", "app \"\"", "catalog"),
    ] {
        assert_eq!(read(&rooted, path), with, "{path} with index.nak");
        assert_eq!(read(&bare, path), without, "{path} without index.nak");
    }
}

#[test]
fn a_symbol_table_of_another_build_stays_out_of_the_catalog() {
    let dir = TempDir::create("symbols");
    let renamed = SYMBOL_TABLE.replacen("nak_render", "nak_paint", 1);
    dir.write(
        "index.nak",
        &build_image_with_symbols(&PUBLISHER_KEY, None, SYMBOL_TABLE),
    );
    dir.write("index.sym", SYMBOL_TABLE.as_bytes());
    dir.write(
        "renamed.nak",
        &build_image_with_symbols(&PUBLISHER_KEY, Some("renamed"), SYMBOL_TABLE),
    );
    dir.write("renamed.sym", renamed.as_bytes());
    dir.write("bare.nak", &build_image(&PUBLISHER_KEY, Some("bare")));
    dir.write("bare.sym", SYMBOL_TABLE.as_bytes());
    let mut notices = Vec::new();
    let catalog = Catalog::load_folder(
        dir.path(),
        &PublisherIdentity::unrotated(derive_pubkey(&PUBLISHER_KEY)),
        &mut notices,
    )
    .unwrap();
    assert_eq!(
        catalog.find_app(b"").unwrap().symbols.as_deref(),
        Some(SYMBOL_TABLE.as_bytes())
    );
    assert!(catalog.find_app(b"renamed").unwrap().symbols.is_none());
    assert!(catalog.find_app(b"bare").unwrap().symbols.is_none());
    for skipped in [
        "Skipped renamed.sym (from another build)",
        "Skipped bare.sym (its .nak does not hold a symbol hash)",
    ] {
        assert!(notices.iter().any(|notice| notice == skipped), "{notices:?}");
    }
}

// Catches an app served without the index its image signs, with the index of another build, or with the index read
// into the catalog in other bytes, and a single file whose index is missing that starts a server anyway
#[test]
fn an_app_whose_signed_asset_index_is_missing_or_of_another_build_does_not_load() {
    let entry = |sha: &[u8]| AssetEntry {
        path: "/photos/a.png",
        len: 3,
        sha256: Sha256::digest(sha).into(),
        size: [4, 2],
    };
    let index = encode_asset_index(&[entry(b"png")]).unwrap();
    let other = encode_asset_index(&[entry(b"gif")]).unwrap();
    let dir = TempDir::create("asset-index");
    dir.write("index.nak", &build_image_with_assets(&PUBLISHER_KEY, None, &index));
    dir.write("index.nakidx", &index);
    let missing = dir.write(
        "missing.nak",
        &build_image_with_assets(&PUBLISHER_KEY, Some("missing"), &index),
    );
    dir.write(
        "stale.nak",
        &build_image_with_assets(&PUBLISHER_KEY, Some("stale"), &index),
    );
    dir.write("stale.nakidx", &other);
    let mut notices = Vec::new();
    let publisher = PublisherIdentity::unrotated(derive_pubkey(&PUBLISHER_KEY));
    let catalog = Catalog::load_folder(dir.path(), &publisher, &mut notices).unwrap();
    assert_eq!(
        catalog.find_app(b"").unwrap().asset_index_bytes().as_deref(),
        Some(&index[..])
    );
    assert!(catalog.find_app(b"missing").is_none());
    assert!(catalog.find_app(b"stale").is_none());
    for skipped in [
        "Skipped missing.nak (its .nak signs an asset index and missing.nakidx is missing beside it)",
        "Skipped stale.nak (stale.nakidx does not match its .nak, it comes from another build or is damaged)",
    ] {
        assert!(notices.iter().any(|notice| notice == skipped), "{notices:?}");
    }
    let error = Catalog::load_file(&missing, &publisher, &mut Vec::new()).err().unwrap();
    assert_eq!(
        error,
        "cannot serve missing.nak: its .nak signs an asset index and missing.nakidx is missing beside it"
    );
}

#[test]
fn two_apps_of_one_app_id_stop_the_load_of_their_folder_and_the_error_names_both_files() {
    let app = build_image(&PUBLISHER_KEY, Some("large"));
    let other_app_of_its_id = build_large_image(&PUBLISHER_KEY, 64);
    for (second, expected) in [
        (
            &app,
            "second.nak is a copy of first.nak, so serve the app under one name",
        ),
        (
            &other_app_of_its_id,
            "first.nak and second.nak carry the same app_id, so give one of them another package or binary name",
        ),
    ] {
        let dir = TempDir::create("same-app-id");
        dir.write("first.nak", &app);
        dir.write("second.nak", second);
        let error = Catalog::load_folder(
            dir.path(),
            &PublisherIdentity::unrotated(derive_pubkey(&PUBLISHER_KEY)),
            &mut Vec::new(),
        )
        .err()
        .unwrap();
        assert_eq!(error, expected);
    }
}

#[test]
fn a_device_name_of_windows_matches_on_its_stem_in_any_case() {
    for name in [
        "CON",
        "con",
        "CON ",
        "con.txt",
        "Con.tar.gz",
        "AUX.",
        "nul",
        "CONIN$",
        "conout$",
        "COM1",
        "lpt9",
        "COM¹",
        "lpt³",
    ] {
        assert!(is_windows_device_name(name), "{name}");
    }
    for name in ["CONSOLE", "COM0", "COM10", "LPT", "hello", "xcon", "COM¹¹"] {
        assert!(!is_windows_device_name(name), "{name}");
    }
    for name in [
        "CON.nak",
        "com1.txt.nak",
        ".nak",
        "..nak",
        "...nak",
        "app..nak",
        "app .nak",
        "app:alt.nak",
        "HIDDEN~1.nak",
    ] {
        assert!(read_single_file_stem(Path::new(name)).is_err(), "{name}");
    }
}
