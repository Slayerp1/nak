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

## Reference

- [`nak://` URI Scheme Specification](uri-scheme.md): syntax, normalization, `?nak-key=`, and security rules.
- [`nakd` Server & Upstream Protocol](../nakd/README.md): embedded `Router`, `--upstream` / `--static`, and wire byte tables.
- [Runnable Examples](../guests/README.md): visual gallery, `.nak` sizes, and build cheatsheet for `guests/`.

## API Stability

NAK is in `0.x`. The guest SDK (`nak-sdk`, `nak-ui`, and `nak.h`) will evolve as real apps exercise it, and `nak-abi` aims to grow additively while remaining open to breaking changes before `1.0`.
