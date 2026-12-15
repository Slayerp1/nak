# hello-c

A counter written in C99 on `nak.h`, with no Rust. Its label comes from a buffer on the stack, and its Reset button stays disabled at 0. CI builds it with Zig and checks its first frame on lavapipe.

## Build

`make` compiles `hello.c` for `riscv32`, links it with `nak-sdk/link.x` and signs `hello-c.nak` with `hello-c.key`. A missing key is generated on the first build.

| Compiler | Command | Needs |
|---|---|---|
| Zig 0.17.1 | `make` | `zig` |
| clang | `make TOOLCHAIN=clang` | `clang`, `ld.lld` and the `libgcc.a` of `riscv64-unknown-elf-gcc` |
| gcc | `make TOOLCHAIN=gcc` | `riscv64-unknown-elf-gcc` |

`ZIG`, `CLANG`, `GCC` and `NAK_PACK` name the programs. `LIBGCC` takes the path of a `libgcc.a` for `rv32im` when clang runs without that gcc.

```sh
cargo build --release -p nak-pack -p nak-host
cd guests/hello-c
make NAK_PACK=../../target/release/nak-pack
../../target/release/nak hello-c.nak
```

## nak.h

`nak.h` holds the guest ABI of `nak-abi` version 1 under the same names with a `Nak` or `NAK_` prefix. Checks in the header stop the build when a size, an alignment or an offset of a struct differs. The test `nak-pack/tests/c_header.rs` compares every constant and every check with `nak-abi`, with no C compiler.

The runtime writes the elements of a frame into the Frame Arena. `nak_ui_open` and `nak_ui_close` nest containers, and `nak_ui_text`, `nak_ui_text_u32` and `nak_ui_button` add leaves. `NAK_MAIN` and `NAK_CROSS` set the alignment of a container. `nak_id` gives the id that `nak-sdk` gives the same name. `nak_route` reads the route of the View. `nak_heap_alloc` takes memory from the heap, and `nak_log_info` writes a line to the `Console` of DevTools.

`nak_ui_text` and `nak_ui_button` copy their text into the Frame Arena, so a buffer on the stack works. `nak_ui_text_static` keeps only the address, for a text in `.rodata`, `.data`, `.bss` or the heap. Pass 0 refuses a text on the stack. `nak_ui_button` with `NAK_DISABLED_ID` draws a disabled button, as `nak-sdk` does.

`NAK_UI_DEPTH`, `NAK_EXT_WORDS` and `NAK_SQE_CAP` are fixed, since every file of a guest shares the arrays they size. A guest that needs more changes them in `nak.h`.

The header defines `memset`, `memcpy` and `memmove` as weak symbols, since clang and gcc lack them on this target. 64-bit division and `float` arithmetic come from the library of the compiler.
