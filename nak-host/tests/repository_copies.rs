#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a panic of a helper of the test fails the test with its message"
)]

use std::fs;
use std::path::Path;

const PERMISSIVE_CRATES: [&str; 6] = ["nak-abi", "nak-ui", "nak-sdk", "nak-pack", "nak-transport", "nakd"];
const DOC_PREFIX: &str = "//!";
const EXAMPLE_START: &str = "//! ```rust,ignore";
const EXAMPLE_END: &str = "//! ```";

#[test]
fn each_crate_carries_the_license_texts_of_the_repository() {
    for crate_name in PERMISSIVE_CRATES {
        assert_same_text(&format!("{crate_name}/LICENSE-MIT"), "licenses/MIT");
        assert_same_text(&format!("{crate_name}/LICENSE-APACHE"), "licenses/Apache-2.0");
    }
    assert_same_text("nak-host/LICENSE", "licenses/MPL-2.0");
}

#[test]
fn the_example_in_the_crate_doc_of_the_sdk_is_the_hello_guest() {
    let lib = read_repository_file("nak-sdk/src/lib.rs");
    let hello = read_repository_file("guests/hello/src/main.rs");
    let example: Vec<&str> = lib
        .lines()
        .skip_while(|line| *line != EXAMPLE_START)
        .skip(1)
        .take_while(|line| *line != EXAMPLE_END)
        .map(|line| {
            let rest = line.strip_prefix(DOC_PREFIX).unwrap_or(line);
            rest.strip_prefix(' ').unwrap_or(rest)
        })
        .collect();
    assert_eq!(
        example,
        hello.lines().collect::<Vec<_>>(),
        "the example in the crate doc of nak-sdk differs from guests/hello/src/main.rs"
    );
}

fn assert_same_text(copy: &str, original: &str) {
    let copy_text = read_repository_file(copy);
    let original_text = read_repository_file(original);
    assert!(
        copy_text.lines().eq(original_text.lines()),
        "{copy} differs from {original}"
    );
}

fn read_repository_file(path: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("nak-host sits inside the repository");
    fs::read_to_string(root.join(path)).unwrap_or_else(|error| panic!("cannot read {path}: {error}"))
}
