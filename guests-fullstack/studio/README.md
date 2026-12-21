# Shared stream studio

A control room for a live stream. Everyone who opens it sees the same studio and edits it live.

The studio holds four sliders, eight switches, three text fields, two text areas and a seven-row rundown table. Visitors edit the Segment, Minutes and Priority columns of the table. The server computes Starts, Ends and Share. A Chaos Bot on the server cycles through 30 s Calm, 10 s Angry and 10 s CHAOS (configurable via `--bot cycle|calm|angry|chaos|storm[:rate]`).

## Files

| Path | What it is |
| :--- | :--- |
| `guest/` | The `.nak` app (`no_std` Rust for `riscv32im`). |
| `server/` | `studio-server`, a Rust binary that serves the routes of the studio behind `nakd --upstream`. |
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

mkdir -p guests-fullstack/studio/site
cargo run --release -p nak-pack -- pack guests-fullstack/studio/guest/target/riscv32im-unknown-none-elf/release/studio --key dev.key --out guests-fullstack/studio/site/studio.nak
```

## Run

Start the studio server in one terminal.

```bash
guests-fullstack/studio/server/target/release/studio-server --data guests-fullstack/studio/state --listen 127.0.0.1:9602
```

Start `nakd` in a second terminal.

```bash
cargo run --release -p nakd -- --key dev.key --port 9601 --upstream studio=127.0.0.1:9602 guests-fullstack/studio/site
```

Open the address that `nakd` prints.

```bash
cargo run --release -p nak-host -- "nak://127.0.0.1:9601/studio?nak-key=<pubkey>"
```

`--data <dir>` names the folder that keeps the studio across restarts. `--listen <addr>` takes a loopback address or `unix:/path`. `studio-server --help` lists every flag.

`nakd` loads `studio.nak` at startup. Press Enter in its terminal after repacking the app to reload it.

## Reset

The administrator resets the studio from the server machine.

```bash
guests-fullstack/studio/server/target/release/studio-server reset --data guests-fullstack/studio/state
```

A running server applies the reset within a quarter of a second and pushes the fresh studio to every visitor. The saved state is removed in both cases.

## Limits

- Each IP may write 40 times a second, with bursts up to 80. `--writes-per-second <N>` changes the rate.
- Each IP may keep 8 studios open, and `--studios-per-ip <N>` changes that.
- The studio server reads the IP of each visitor from `nakd`, which keeps the cap of connections per IP.
- The server checks every slot index, row, column, value range and text length it receives.
- Texts are refused when they hold a URL, a domain, an email or a word of `words.txt` (or a file passed via `--words <file>`). The reason shows next to the field.

## Tests

```bash
cd guests-fullstack/studio/server
cargo test --release
```

The tests cover the filter, the range and length checks, the computed columns, the saved state and the write limit.
