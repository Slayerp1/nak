//! A resize of the window of nak on Windows, run through the real binary.
#![cfg(windows)]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the test fails the test with its message"
)]

use std::env;
use std::fs;
use std::process::{self, Command};

const NAK: &str = env!("CARGO_BIN_EXE_nak");

// Catches a resize that builds a swapchain for a size, which takes 11 ms on the driver of AMD and shakes the text while the
// window resizes.
#[test]
#[ignore = "opens a window of nak and resizes it for 20 s"]
fn a_resize_draws_every_size_in_the_first_swapchain() {
    let data_dir = env::temp_dir().join(format!("nak-resize-{}", process::id()));
    let output = Command::new(NAK)
        .arg("--measure-resize")
        .env("NAK_DATA_DIR", &data_dir)
        .output()
        .expect("nak runs");
    let _ = fs::remove_dir_all(&data_dir);
    let printed = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "nak failed: {printed}");
    let read_count = |name: &str| -> u64 {
        let line = printed.lines().find_map(|line| line.strip_prefix(name));
        line.unwrap_or_else(|| panic!("no {name} in: {printed}"))
            .trim()
            .parse()
            .expect("a count")
    };
    assert!(read_count("resizes_drawn") > 0, "the window did not resize: {printed}");
    assert_eq!(read_count("swapchains_built"), 1);
    assert!(
        !printed.contains("validation "),
        "the validation layer reports an error: {printed}"
    );
}
