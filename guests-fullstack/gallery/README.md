# Gallery

A photo gallery for NAK. It shows photos from a folder of the server and pictures that the backend draws.
Each photo has reactions and comments that update live.

## Files

| Path | What it is |
| :--- | :--- |
| `guest/` | The app, a Rust crate built for `riscv32im-unknown-none-elf`. |
| `backend/backend.py` | The backend behind `nakd --upstream`, Python 3 with the standard library only. |
| `wordlist.txt` | The blocked words and the top-level domains of the comment filter, under `MIT OR Apache-2.0`. |

## Run it

Run every command from the repository root. Generate a dev signing key once with `nak-pack keygen dev.key`.

```bash
cd guests-fullstack/gallery/guest
cargo build --release
cd ../../..

mkdir -p guests-fullstack/gallery/site/gallery/photos
cp guests/showcase/assets/photo-* guests-fullstack/gallery/site/gallery/photos/
cargo run --release -p nak-pack -- pack guests-fullstack/gallery/guest/target/riscv32im-unknown-none-elf/release/gallery --key dev.key --assets guests-fullstack/gallery/site/gallery --out guests-fullstack/gallery/site/gallery.nak
```

Start the backend in one terminal.

```bash
python guests-fullstack/gallery/backend/backend.py --data guests-fullstack/gallery/data --port 9702
```

Start `nakd` in a second terminal. Indexed `/photos/*` paths answer from disk ahead of `--upstream`, while unindexed paths go to `backend.py`.

```bash
cargo run --release -p nakd -- --key dev.key --port 9701 --upstream gallery=127.0.0.1:9702 guests-fullstack/gallery/site
```

Open the address that `nakd` prints.

```bash
cargo run --release -p nak-host -- "nak://127.0.0.1:9701/gallery?nak-key=<pubkey>"
```

Add `--one-file` to pack the app and its photos into one `.nak` file that `nakd` serves directly.

```bash
cargo run --release -p nak-pack -- pack guests-fullstack/gallery/guest/target/riscv32im-unknown-none-elf/release/gallery --key dev.key --assets guests-fullstack/gallery/site/gallery --one-file --out guests-fullstack/gallery/gallery.nak
cargo run --release -p nakd -- --key dev.key --port 9701 --upstream 127.0.0.1:9702 guests-fullstack/gallery/gallery.nak
```

`nakd` loads `.nak` files at startup. Press Enter in its terminal after repacking the app to reload it.

## How it works

- The route holds the filter and the open photo, as in `?tag=city&photo=photo-2`. A link to that route opens the same view.
- `prefetch_route = true` makes `nakd` send the reply of the opening route with the app. The first frame shows the photos.
- A new filter keeps the previous photos on screen until its reply arrives (`Query::fetch_swr`).
- `--assets` writes a signed asset index (`gallery.nakidx`, or embedded with `--one-file`). `nak` knows each indexed photo's size upfront and checks every file against its signed SHA-256 hash. `nakd` serves those indexed paths from the folder or one-file `.nak` ahead of `--upstream`.
- The backend sends each photo's dimensions, so the open photo lays out at its aspect ratio from the first frame (`ui.image_path_sized`).
- An open photo follows `/live/<photo>`, a stream that sends its reactions and comments after each change.
- The guest checks a comment before it sends it, and the backend checks it again with the same rules.
- A refused comment shows the reason under the comment field.
- Below 1281 px the open photo sits above a grid of previews, and a click on a preview jumps to it through `#hero`.
- From 1281 px the previews sit in one column beside the open photo, and from 1560 px in two columns.
- In the side layouts every part of a preview grows with the window through `cq_track` and `cq_linear`.
- The backend keeps the newest 30 comments of each photo in `data/gallery.json`, each with its time. The file survives a restart of the backend.

## The comment filter

`guest/src/filter.rs` and `WordList` in `backend/backend.py` apply the same rules in the same order.

1. A comment of only spaces is refused.
2. A comment longer than 280 bytes of UTF-8 is refused.
3. Each word split on spaces, with brackets, quotes and end punctuation trimmed, is checked for an address.
4. A word with `://` or a word that starts with `www.` is a link.
5. A word with `@` before a domain is an email address.
6. A domain has two or more labels of `a-z`, `0-9` and `-`, and its last label is listed under `[tlds]`.
7. Each run of ASCII letters and digits is checked against `[words]`, and a trailing `*` matches a prefix.
