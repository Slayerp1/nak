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

`nak notes.md` opens a Markdown file in the built-in viewer, a sandboxed `.nak` app embedded in `nak`. Dropping a file on the window or typing a path such as `./notes.md` in the address bar works the same way. Typing a bare `notes.md` in the address bar shows a hint for both `./notes.md` and `nak://notes.md`, since `.md` is also a top-level domain. Open pages watch their files on disk, so saving in an editor updates the page, its menu, and its pictures within a second without losing your scroll position. On Windows, `nak --register` adds `nak` to the `Open with` menu for `.md` files, and on Linux an installed `nak` appears in the full application list.

`nak my-book/src` opens a folder of pages with a menu on the left, or behind a button at the top of a narrow window. The menu comes from `SUMMARY.md` in the [mdBook](https://rust-lang.github.io/mdBook/format/summary.html) format. A folder without one lists its pages by their first heading, with the `index.md` or `README.md` of each folder first. When no `index.nak` is present, a folder containing `.nak` files opens as a list of its apps and Markdown files unless it has a `SUMMARY.md` or `index.md`. A folder with a single page shows it without a menu.

`nak my-book` also opens an mdBook directly. When a folder has a `book.toml` whose `src` directory contains `SUMMARY.md`, `nak` opens that directory instead, unless the folder itself opens as an app or an app list. `{{#include}}` and `{{#rustdoc_include}}` directives expand with mdBook line ranges and anchors and reload when the included file is saved. Includes can only read files inside the `book.toml` directory, excluding dotfiles, keys, and `.nak` files. Directives whose file is missing, outside that directory, or past the limits (256 includes per page, 64 MB combined read and write) stay as written. Pages that exceed 16 MB after expansion do not open.

- **Formatting:** headings, lists, task lists, quotes, code blocks, tables, links, and local PNG, JPEG, and WebP images.
- **HTML tags:** `<details>`, aligned blocks (`align` with `left`, `center`, or `right`), headings, links, images with `width` or `height`, `<br>`, `<hr>`, `<pre>`, `<sup>`, `<sub>`, and inline bold, italic, and code tags. HTML lists and tables flatten to lines of text. Unknown tags are stripped while keeping their text, and `<script>` and `<style>` are omitted with their content.
- **Links:** links to other `.md` files open in the same view, `#section` links follow GitHub heading anchors and open any closed `<details>` enclosing the target, and links to other UTF-8 files open as code. A link to `page.html` falls back to `page.md` when no `.html` file exists, matching mdBook chapter links. Links cannot leave the opened folder.
- **Remote pictures:** nak does not fetch them, so their alt text shows as a link.
- **Limits:** files up to 16 MB open. A page too large to format within one frame (about 1 MB of typical documentation) shows as plain text.

### Packing Pages into a Site

`nak-pack pack` turns a folder of pages, or one Markdown file, into a signed `.nak` file that holds the viewer, the pages, and every file they link to.

```bash
nak-pack pack my-book --key publisher.key --out my-book.nak
nak-pack pack README.md --key publisher.key --out my-project.nak --title "My Project"
```

The file opens with a double click, and `nakd` serves it from its folder at `nak://<host>/my-book`.

- **Pages:** a folder with `SUMMARY.md` packs the pages it lists, and any other folder packs all of its Markdown files. An mdBook root packs its `src` directory. A single file packs itself and builds a menu from the pages its links reach. In all cases, every linked page and file inside the folder is included.
- **Includes:** `{{#include}}` and `{{#rustdoc_include}}` directives are expanded into the packed pages. The included source files stay out of the site.
- **Left out:** links above the folder, names that start with a dot, keys, and apps. The command prints a warning with the file and line number for each link it could not follow and each include it could not expand.
- **Home:** the first page of the menu opens at `/`.
- **Links:** a link to a folder opens its `index.md` or `README.md`, and a link without an extension opens the `.md` file of that name first.
- **Identity:** the site name comes from `--name` or the `--out` file name without `.nak`. Keep it the same across updates, and give each site under one key a distinct name (clients treat two sites with the same key and name as versions of one site). The version defaults to the current Unix time in seconds, and `--app-version <n>` fixes it for reproducible builds.

### Pages from a Backend

A site can also serve dynamic pages. Any path outside the packed files goes to the app's backend, either a `Router` route or an `--upstream` server ([Chapter 4](04-networking-and-nakd.md#running-and-extending-nakd)). The viewer renders any text reply (`Reply::text`) as Markdown at any path, preserving `?query`, alongside the packed `SUMMARY.md` menu.

```rust
Router::new().query("/posts/:id", |req: &Request| {
    let id = req.param("id").unwrap_or_default();
    Ok(Reply::text(format!("# Post {id}\n\n[All posts](/posts)")))
})
```

When the first link in `SUMMARY.md` is `/`, the home page comes from the backend too. The publisher's signature covers only the packed files. Backend pages carry the trust of the server that serves them, as in any app with a backend.

## Reference

- [`nak://` URI Scheme Specification](uri-scheme.md): syntax, normalization, `?nak-key=`, and security rules.
- [`nakd` Server & Upstream Protocol](../nakd/README.md): embedded `Router`, `--upstream` / `--static`, and wire byte tables.
- [Runnable Examples](../guests/README.md): visual gallery, `.nak` sizes, and build cheatsheet for `guests/`.

## API Stability

NAK is in `0.x`. The guest SDK (`nak-sdk`, `nak-ui`, and `nak.h`) will evolve as real apps exercise it, and `nak-abi` aims to grow additively while remaining open to breaking changes before `1.0`.
