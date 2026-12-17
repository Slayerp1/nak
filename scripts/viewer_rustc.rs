//! `RUSTC_WRAPPER` used by `scripts/viewer.py`. Cargo hashes the checkout path and host platform into crate `-C metadata`,
//! which changes mangled symbol names and output ordering. This wrapper replaces guest crate metadata with
//! `<package>-<version>` so the packed viewer is byte-identical across machines.

use std::env;
use std::process::{Command, exit};

const GUEST_TARGET: &str = "riscv32im-unknown-none-elf";

fn main() {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|arg| arg == GUEST_TARGET)
        && let Some(metadata) = args.iter_mut().find(|arg| arg.starts_with("metadata="))
    {
        let [name, version] = ["CARGO_PKG_NAME", "CARGO_PKG_VERSION"].map(|key| env::var(key).expect("Cargo sets it"));
        *metadata = format!("metadata={name}-{version}");
    }
    let status = Command::new(&args[0]).args(&args[1..]).status().expect("rustc runs");
    exit(status.code().unwrap_or(1));
}
