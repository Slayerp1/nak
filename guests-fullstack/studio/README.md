# Shared stream studio

A control room for a live stream. Everyone who opens it sees the same studio and edits it live.

The studio holds four sliders, eight switches, three text fields, two text areas and a seven-row rundown table. Visitors edit the Segment, Minutes and Priority columns of the table. The server computes Starts, Ends and Share. A Chaos Bot on the server cycles through 30 s Calm, 10 s Angry and 10 s CHAOS (configurable via `--bot cycle|calm|angry|chaos|storm[:rate]`).

## Files

| Path | What it is |
| :--- | :--- |
| `guest/` | The `.nak` app (`no_std` Rust for `riscv32im`). |
| `server/` | `studio-server`, a Rust binary that embeds `nakd` and serves the app. |
| `shared/proto.rs` | The wire format, compiled into the guest and the server. |
| `words.txt` | The word list of the text filter, under `MIT OR Apache-2.0`. |

## Build

Run every command from the repository root. A signing key comes from `nak-pack keygen dev.key`.

```bash
cd guests-fullstack/studio/guest
cargo build --release
cd ../server
cargo build --release
cd ../../..

cargo run --release -p nak-pack -- pack guests-fullstack/studio/guest/target/riscv32im-unknown-none-elf/release/studio --key dev.key --out studio.nak
```

## Run

```bash
guests-fullstack/studio/server/target/release/studio-server --data guests-fullstack/studio/state --key dev.key --port 9601 studio.nak
```

The server prints the address of the studio with its key. Open that address in `nak`.

```bash
cargo run --release -p nak-host -- "nak://127.0.0.1:9601/?nak-key=<pubkey>"
```

`--data <dir>` names the folder that keeps the studio across restarts. Every other flag goes to `nakd`, so `studio-server --help` lists them. The server adds `--max-connections-per-ip 16` when the command line does not set it.

The server loads `studio.nak` when it starts. Restart it after you pack a new build.

## Reset

The administrator resets the studio from the server machine.

```bash
guests-fullstack/studio/server/target/release/studio-server reset --data guests-fullstack/studio/state
```

A running server applies the reset within a quarter of a second and pushes the fresh studio to every visitor. The saved state is removed in both cases.

## Limits

- Each IP may write 40 times a second, with bursts up to 80. `--writes-per-second <N>` changes the rate.
- Each IP may keep 8 studios open, and `--studios-per-ip <N>` changes that. `nakd` allows 16 connections per IP.
- The server checks every slot index, row, column, value range and text length it receives.
- Texts are refused when they hold a URL, a domain, an email or a word of `words.txt` (or a file passed via `--words <file>`). The reason shows next to the field.

## Tests

```bash
cd guests-fullstack/studio/server
cargo test --release
```

The tests cover the filter, the range and length checks, the computed columns, the saved state and the write limit.
