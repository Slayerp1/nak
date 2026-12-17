# NAK Developer Guide

This guide teaches the mental models behind building `.nak` apps and running `nakd` servers. Each chapter pairs with runnable examples in [`guests/`](../guests/README.md) and [`guests-fullstack/`](../guests-fullstack).

Exact method signatures, flags, and ABI structs live in the Rust API documentation:

- **Online (`main`):** [nak-labs.github.io/nak](https://nak-labs.github.io/nak/)
- **Local:** `cargo doc --no-deps -p nak-sdk -p nak-ui -p nak-abi --open`

## Chapters

1. [Your First App](01-first-app.md): `nak_main!`, immediate-mode `render()`, persistent state, build and pack workflow, debugging, and guest limits.
2. [Layout and Responsive UI](02-layout-and-responsive.md): boxes, layout modes, fluid lengths, viewport validity intervals, scrolling, sticky headers, and images.
3. [Input, Timers, and State](03-input-and-state.md): controls, focus and `TextBuffer`, host-side hover and drag handles, animations, timers, raw capture, watches, and accessibility.
4. [Networking, Keys, and `nakd`](04-networking-and-nakd.md): `Query`, `Action`, `Stream`, links and routes, publisher keys and delegation, `nakd` backends, and VPS deployment.
5. [C and Other Languages](05-c-and-other-languages.md): targeting the `rv32im` ABI outside Rust, with side-by-side `nak-sdk` and C99 (`nak.h`) examples.

## Markdown Files

`nak notes.md` opens a Markdown file in the built-in viewer, a sandboxed `.nak` app embedded in `nak`. Dropping a file on the window or typing a path such as `./notes.md` in the address bar works the same way. Typing a bare `notes.md` in the address bar shows a hint for both `./notes.md` and `nak://notes.md`, since `.md` is also a top-level domain. Reload re-reads the file from disk.

`nak my-book/src` opens a folder of pages with a menu on the left, or behind a button at the top of a narrow window. The menu comes from `SUMMARY.md` in the [mdBook](https://rust-lang.github.io/mdBook/format/summary.html) format. A folder without one lists its pages by their first heading, with the `index.md` or `README.md` of each folder first. When no `index.nak` is present, a folder containing `.nak` files opens as a list of its apps and Markdown files unless it has a `SUMMARY.md` or `index.md`. A folder with a single page shows it without a menu.

- **Formatting:** headings, lists, task lists, quotes, code blocks, tables, links, and local PNG, JPEG, and WebP images.
- **HTML tags:** `<details>`, aligned blocks (`align` with `left`, `center`, or `right`), headings, links, images with `width` or `height`, `<br>`, `<hr>`, `<pre>`, `<sup>`, `<sub>`, and inline bold, italic, and code tags. HTML lists and tables flatten to lines of text. Unknown tags are stripped while keeping their text, and `<script>` and `<style>` are omitted with their content.
- **Links:** a link to another `.md` file opens in the same view, `#section` links follow GitHub heading anchors and open any closed `<details>` enclosing the target, and a link to any other UTF-8 file opens as code. Links cannot leave the opened folder.
- **Remote pictures:** nak does not fetch them, so their alt text shows as a link.
- **Limits:** files up to 16 MB open. A page too large to format within one frame (about 1 MB of typical documentation) shows as plain text.

## Reference

- [`nak://` URI Scheme Specification](uri-scheme.md): syntax, normalization, `?nak-key=`, and security rules.
- [`nakd` Server & Upstream Protocol](../nakd/README.md): embedded `Router`, `--upstream` / `--static`, and wire byte tables.
- [Runnable Examples](../guests/README.md): visual gallery, `.nak` sizes, and build cheatsheet for `guests/`.

## API Stability

NAK is in `0.x`. The guest SDK (`nak-sdk`, `nak-ui`, and `nak.h`) will evolve as real apps exercise it, and `nak-abi` aims to grow additively while remaining open to breaking changes before `1.0`.
