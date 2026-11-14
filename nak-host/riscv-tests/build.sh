#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
zig="${ZIG:-D:/dev/Zig/lang/zig.exe}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo build --quiet --manifest-path "$repo/Cargo.toml" -p nak-pack
pack="$repo/target/debug/nak-pack"
printf '\x15%.0s' {1..32} > "$work/test.key"
for suite in rv32ui rv32um; do
  rm -f "$here/$suite"/*.nak
  for source in "$here/$suite"/*.S; do
    name="$(basename "$source" .S)"
    "$zig" cc -target riscv32-freestanding-none -mcpu=generic_rv32+m -mno-relax -nostdlib \
      -Wl,--entry=nak_render -T "$repo/nak-sdk/link.x" \
      -I "$here" -I "$here/macros/scalar" -o "$work/$name.elf" "$source"
    "$pack" pack "$work/$name.elf" --key "$work/test.key" --out "$work/$name.nak" > /dev/null
    cp "$work/$name.nak" "$here/$suite/$name.nak"
  done
done
