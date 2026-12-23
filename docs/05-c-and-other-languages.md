# 5. C and Other Languages

NAK's sandbox executes standard 32-bit RISC-V (`rv32im`) ELF binaries, so any language that compiles to `rv32im` can build `.nak` apps without Rust.

## What is needed for a Language Port

To target NAK from another language, a port provides four pieces:

1. **Linker layout (`nak-sdk/link.x`):** Place `.text` at VMA `0x0001_0000`, `.rodata` on the next 16 KiB page boundary, `.data`/`.bss` in the writable data region, and a non-alloc `.nak_manifest` section holding `NakManifestSection` (ABI version, 16-byte `app_id`, `app_version`, `permissions`, `stack_size`, `frame_arena_size`, `heap_size`, `flags`, `title`, and `description`).
2. **Entry point (`nak_render`):** Export `void nak_render(NakFrameContext *frame)` matching the `rv32im` ILP32 calling convention. The sandbox jumps to `nak_render` on every frame and traps cleanly on return.
3. **ABI structs and constants:** Mirror `nak-abi` v2 (`FrameContext`, `UiElement`, style-extension words in `nak_ext_table`, `InputEvent`, `Sqe`, `Cqe`, `WatchEntry`) with exact `#[repr(C)]` sizes, alignments, and field offsets. Verify them at compile time (as `guests/hello-c/nak.h` does with its `NAK_CHECK` negative-array typedef macro, cross-checked against `nak-abi` by `nak-pack/tests/c_header.rs`).
4. **Packing (`nak-pack pack`):** Sign the resulting `rv32im` ELF into a `.nak` file and `.sym` table:
   ```bash
   nak-pack pack path/to/app.elf --key dev.key --out app.nak
   ```

## Side-by-Side: Rust (`nak-sdk`) vs C99 (`nak.h`)

[`guests/hello-c/nak.h`](../guests/hello-c/nak.h) provides the complete v2 ABI structs and a minimal immediate-mode runtime in a single C99 header. Here is how core constructs translate between Rust and C99:

| Concept | Rust (`nak-sdk`) | C99 (`guests/hello-c/nak.h`) |
| :--- | :--- | :--- |
| Manifest & entry | `nak_main!(render, state: App = ..., title = "Hello");` | `NAK_MANIFEST("Hello", "...");` + `void nak_render(NakFrameContext *frame)` |
| Persistent state | `App` struct passed as `&mut App` | File-scope `static` variables (zero-initialized stays in `.bss`) |
| Element IDs | `const ADD: u64 = id("add");` | `uint64_t add = nak_id("add");` (same FNV hash) |
| Read click | `if frame.clicked_id() == ADD { ... }` | `if (frame->clicked_id == add) { ... }` |
| Environment flags | `frame.uses_dark_mode()`, `frame.uses_high_contrast()`, `frame.uses_reduced_motion()` | `frame->env_flags & NAK_ENV_DARK` (also `NAK_ENV_HIGH_CONTRAST`, `NAK_ENV_REDUCED_MOTION`) |
| Theme for apps | `frame.user_palette()` | `NakUserPaletteInput` when `NAK_FRAME_INPUT_USER_PALETTE` is set (see [below](#theme-for-apps-in-c)) |
| Container nesting | `ui.container(style, \|ui\| { ... });` | `nak_ui_open(&ui, elem); ... nak_ui_close(&ui);` |
| Static text (zero-copy) | `ui.text(style, "Hello")` | `nak_ui_text_static(&ui, elem, "Hello");` |
| Dynamic / stack text | `ui.text(style, ("Clicks: ", n))` | `nak_ui_text_n(&ui, elem, buf, len);` (copies into Frame Arena) |
| Disabled button | `ui.button(DISABLED_ID, "Reset", Variant::Ghost);` | `nak_ui_button(&ui, NAK_DISABLED_ID, "Reset");` |
| Label of a field | `ui.label_for(NAME, "Name");` | An ext record `{NAK_EXT_MORE, NAK_EXT_LABEL_FOR, (uint32_t)name, (uint32_t)(name >> 32)}` from `nak_ui_write_ext` with `NAK_A11Y_TAKES_POINTER` |
| Slider | `ui.slider(ID, &mut value);` (or `frame.find_changed_value(ID)`) | An ext record `{NAK_EXT_MORE, NAK_EXT_SLIDER, before \| after << 16, page_before \| page_after << 16}` (`NAK_SLIDER_KEY_NONE` leaves a key to the page) with `NAK_ROLE_SLIDER` and `NAK_A11Y_TAKES_POINTER`, reading `ev.kind == NAK_EVENT_VALUE_CHANGED` (`ev.payload.value_changed.value`) |
| Color picker part | `ui.color_picker(ID, &mut app.color)` (with `.alpha()`) | A `NAK_LEAF_PIXELS` element (`text_len = 0`) with `NAK_ROLE_SLIDER`, `NAK_A11Y_TAKES_POINTER`, id `picker_id + part`, left padding half the handle width, and `{NAK_EXT_MORE, NAK_EXT_COLOR_FIELD, rgba, part}` (`NAK_COLOR_FIELD_SQUARE`, `NAK_COLOR_FIELD_HUE`, `NAK_COLOR_FIELD_ALPHA`), reading `NAK_EVENT_VALUE_CHANGED` under `picker_id` (`value` is `0xRRGGBBAA`) |
| Logging | `nak_sdk::log::info("ready");` | `nak_log_info(&ui, "ready");` |
| Manifest flags | `prefers_app_mode = true` in `nak_main!` | `NAK_MANIFEST_PREFERS_APP_MODE` as the flags argument of `NAK_MANIFEST_SIZED` |

### Minimal C99 Counter

A trimmed example based on [`guests/hello-c/hello.c`](../guests/hello-c/hello.c) (the full file also renders the live count with `nak_ui_text_n` and a disabled Reset button):

```c
#include "nak.h"

NAK_MANIFEST("Hello from C", "A counter written in C on nak.h");

static uint32_t clicks;

void nak_render(NakFrameContext *frame) {
    uint64_t add = nak_id("add");
    if (frame->clicked_id == add) {
        clicks++;
    }
    NakUi ui;
    nak_ui_begin(&ui, frame);
    NakUiElement page = { .padding = {24, 24, 24, 24}, .gap = 12, .bg_color = NAK_PALETTE_MOCHA_BG };
    nak_ui_open(&ui, page);
    NakUiElement heading = { .font_size = 24, .text_color = NAK_PALETTE_MOCHA_TEXT };
    nak_ui_text_static(&ui, heading, "Hello from C");
    nak_ui_button(&ui, add, "Add one");
    nak_ui_close(&ui);
    nak_ui_end(&ui);
}
```

### Theme for Apps in C

When `NAK_FRAME_INPUT_USER_PALETTE` is set, a `NakUserPaletteInput` sits at the end of the input region, or right before `NakRightClickInput` when `NAK_FRAME_INPUT_RIGHT_CLICK` is also set. Its last word is the color count, and the `0xRRGGBBAA` colors immediately precede it in `Palette` field order (`bg`, `card`, `surface`, `surface_hover`, `surface_active`, `border`, `text`, `text_muted`, `primary`, `primary_hover`, `primary_active`, `on_primary`, `accent`, `accent_hover`, `success`, `warning`, `danger`). A later Host can append more colors after these 17, so locate the first color using the count:

```c
static const uint32_t *find_user_palette(NakUi *ui) {
    const NakFrameContext *frame = ui->frame;
    if ((frame->input_flags & NAK_FRAME_INPUT_USER_PALETTE) == 0) {
        return 0;
    }
    uint32_t end = frame->frame_arena_offset + frame->frame_arena_size;
    if (frame->input_flags & NAK_FRAME_INPUT_RIGHT_CLICK) {
        end -= sizeof(NakRightClickInput);
    }
    ui->output_flags |= NAK_FRAME_OUTPUT_USER_PALETTE;
    const uint32_t *count = (const uint32_t *)(uintptr_t)(end - 4);
    return count - *count;
}
```

`NAK_FRAME_OUTPUT_USER_PALETTE` tells `nak` to draw the frame as written. Set it on `ui->output_flags`, because `nak_ui_end` overwrites `frame->output_flags`. Set it only when `NAK_FRAME_INPUT_USER_PALETTE` is set, since `nak` 0.2 refuses a frame that sets it otherwise.

The returned pointer is valid only until `nak_render` returns. Copy the colors if you keep them across frames. `nak_ui_button` always paints with Mocha colors, so an app that sets this flag should draw its buttons as plain elements.

Build and run `hello-c` with Zig (`make`), `clang` (`make TOOLCHAIN=clang`), or `riscv64-unknown-elf-gcc` (`make TOOLCHAIN=gcc`):

```bash
cargo build --release -p nak-pack -p nak-host
cd guests/hello-c
make NAK_PACK=../../target/release/nak-pack
../../target/release/nak hello-c.nak
```

## Notes on `guests/hello-c` and `guests/doom`

- **`guests/hello-c`** is MIT-0 licensed and currently provides low-level element emission, basic text/button helpers, heap allocation, route reading, and Console logging. Expanding `nak.h` into a full C99 widget and networking SDK is an open contributor task.
- **`guests/doom`** compiles a real 80-file C codebase (`doomgeneric`) to `rv32im` with `zig cc` and renders into a NAK pixel buffer. Note that `guests/doom` lives in its own separate Cargo workspace (so the main `guests/` workspace never requires Zig or DOOM), and `doom.nak` is licensed under **GPL-2.0** (unlike the other examples in `guests/`, which are MIT-0).

---

**Companion examples:** [`guests/hello-c`](../guests/hello-c/README.md), [`guests/doom`](../guests/doom/README.md) · **Reference:** [`nak://` URI Scheme Specification](uri-scheme.md)
