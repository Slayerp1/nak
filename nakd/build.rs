#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a panic of a build script fails the build with its message"
)]

use std::env;

use windows_resources::write_resources;

#[path = "../nak-pack/build/windows_resources.rs"]
mod windows_resources;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../nak-pack/build/windows_resources.rs");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        write_resources("nakd.exe", "NAK server", &[]);
    }
}
