# doom

DOOM as a NAK guest. The C code of [doomgeneric](https://github.com/ozkl/doomgeneric) and the shareware `doom1.wad` stay outside this repository. The full source of `doom.nak`, doomgeneric included, is in [nak-labs/doomgeneric](https://github.com/nak-labs/doomgeneric).

## Build

`build.rs` compiles 80 files of doomgeneric, `src/guard.c` and `src/hud.c` with `zig cc` into `libdoom.a`. The Rust crate links it with the C library subset in `src/libc.rs` and the headers in `include/`.

| Variable | Default | Holds |
|---|---|---|
| `DOOM_DIR` | required | `doomgeneric/` at commit `e257a09` and `wad/doom1.wad` |
| `ZIG` | `zig` (from `PATH`) | Zig 0.17.1 |

Run from the repository root (generate `dev.key` once if it does not exist yet):

```bash
cd guests/doom
cargo build --release
cd ../..
cargo run --release -p nak-pack -- keygen dev.key
cargo run --release -p nak-pack -- pack guests/doom/target/riscv32im-unknown-none-elf/release/doom --key dev.key --out doom.nak
```

The crate has a separate `[workspace]` table, so `cargo test` and the `guests/` workspace never need Zig or DOOM.

## Play

A click on the pane sends it the keys, and Esc held for 600 ms takes them back. Leaving the pane during a game opens the DOOM menu, which pauses it.

Saves live in the guest's memory until Reload or the pane closes. Quit and DOOM's own errors stop the game on a card, and Reload starts it again.
