# hello-c

A counter written in C99 on `nak.h`, with no Rust. CI builds it with Zig and checks its first frame on lavapipe.

## Build

`make` compiles `hello.c` for `riscv32`, links it with `nak-sdk/link.x` and signs `hello-c.nak` with `hello-c.key`. A missing key is generated on the first build.

| Compiler | Command | Needs |
|---|---|---|
| Zig 0.17.1 | `make` | `zig` |
| clang | `make TOOLCHAIN=clang` | `clang`, `ld.lld` and the `libgcc.a` of `riscv64-unknown-elf-gcc` |
| gcc | `make TOOLCHAIN=gcc` | `riscv64-unknown-elf-gcc` |

`ZIG`, `CLANG`, `GCC` and `NAK_PACK` name the programs. `LIBGCC` takes the path of a `libgcc.a` for `rv32im` when clang runs without that gcc.

```sh
make NAK_PACK=../../target/debug/nak-pack
nak hello-c.nak
```

## nak.h

`nak.h` holds the guest ABI of `nak-abi` version 1 under the same names with a `Nak` or `NAK_` prefix. Checks in the header stop the build when a size, an alignment or an offset of a struct differs. The test `nak-pack/tests/c_header.rs` compares every constant and every check with `nak-abi`, with no C compiler.

The runtime writes the elements of a frame into the Frame Arena. `nak_ui_open` and `nak_ui_close` nest containers, and `nak_ui_text`, `nak_ui_text_u32` and `nak_ui_button` add leaves. `nak_id` gives the id that `nak-sdk` gives the same name. `nak_heap_alloc` takes memory from the heap, and `nak_log_info` writes a line to the `Console` of DevTools.

The header defines `memset`, `memcpy` and `memmove` as weak symbols, since clang and gcc lack them on this target. 64-bit division and `float` arithmetic come from the library of the compiler.
