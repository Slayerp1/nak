# Mines

A mines game with best times for each size.

A left click reveals a tile, and a right click flags it. A left click on a number whose flags around it match the number reveals the other tiles around it. Enter or Space reveals the focused tile, and `Menu` or `Shift+F10` flags it. The first tile of a game is always safe. After a win, your name joins the best times of that size. A name takes 1 to 16 characters.

## Files

| Path | What it is |
| :--- | :--- |
| `guest/` | The `.nak` app (`no_std` Rust for `riscv32im`). |
| `server/` | `mines-server`, a Rust binary that serves the games and the best times behind `nakd --upstream`. |
| `shared/proto.rs` | The wire format and the board, compiled into the guest and the server. |

## Build

Run every command from the repository root. A signing key comes from `nak-pack keygen dev.key`.

```bash
cd guests-fullstack/mines/guest
cargo build --release
cd ../server
cargo build --release
cd ../../..

mkdir -p guests-fullstack/mines/site
cargo run --release -p nak-pack -- pack guests-fullstack/mines/guest/target/riscv32im-unknown-none-elf/release/mines --key dev.key --out guests-fullstack/mines/site/mines.nak
```

## Run

Start the mines server in one terminal.

```bash
guests-fullstack/mines/server/target/release/mines-server --data guests-fullstack/mines/state --listen 127.0.0.1:9612
```

Start `nakd` in a second terminal.

```bash
cargo run --release -p nakd -- --key dev.key --port 9611 --upstream mines=127.0.0.1:9612 guests-fullstack/mines/site
```

Open the address that `nakd` prints.

```bash
cargo run --release -p nak-host -- "nak://127.0.0.1:9611/mines?nak-key=<pubkey>"
```

`--data <dir>` names the folder of the database of best times. `--listen <addr>` takes a loopback address or `unix:/path`. `mines-server --help` lists every flag.

## Limits

- The server places the mines after the first click, away from that tile and its neighbours.
- The time of a game is the server time from its start to the arrival of the win. The name follows in a second request, so typing it adds no time.
- The database keeps the ten fastest times of each size.
- Each IPv4 address and each IPv6 /56 may start 2 games a second, with bursts up to 4.
- The server holds 100,000 games at most. A game expires one hour after it starts, and a won time without a name one hour after the win.

## Tests

```bash
cd guests-fullstack/mines/server
cargo test --release
```

The test checks that the saved time ends at the win, without the time to type the name.
