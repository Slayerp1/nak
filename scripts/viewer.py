"""Builds the embedded Markdown viewer in guests/viewer and writes the compressed .nak image into nak-pack/viewer.

    python scripts/viewer.py
    python scripts/viewer.py --check

The image is signed with the public seed in nak-pack/viewer/viewer.seed, which nak accepts only for its embedded viewer.
--check rebuilds the image and fails if it differs from the committed copy.

Builds are reproducible across checkout paths and host platforms because viewer_rustc.rs normalizes Cargo crate metadata.
"""

import argparse
import os
import subprocess
import sys
import tempfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GUESTS = ROOT / "guests"
WRAPPER = ROOT / "scripts" / "viewer_rustc.rs"
SEED = ROOT / "nak-pack" / "viewer" / "viewer.seed"
OUTPUT = ROOT / "nak-pack" / "viewer" / "viewer.nak.zlib"
COMPRESSION_LEVEL = 9


def main():
    parser = argparse.ArgumentParser(description="Build the viewer and write it into nak-pack/viewer.")
    parser.add_argument("--check", action="store_true", help="fail when the committed viewer differs from the build")
    args = parser.parse_args()
    # nak-pack embeds OUTPUT via include_bytes!, so create an empty placeholder if missing so nak-pack can compile.
    if not OUTPUT.exists():
        OUTPUT.write_bytes(b"")
    image = build_image()
    if args.check:
        if inflate(OUTPUT.read_bytes()) != image:
            print(f"{OUTPUT.relative_to(ROOT)} differs from guests/viewer, run scripts/viewer.py", file=sys.stderr)
            return 1
        return 0
    OUTPUT.write_bytes(zlib.compress(image, COMPRESSION_LEVEL))
    print(f"wrote {OUTPUT} with an image of {len(image)} bytes")
    return 0


def build_image():
    with tempfile.TemporaryDirectory() as temp:
        temp = Path(temp)
        wrapper = temp / "viewer_rustc.exe"
        run(["rustc", "--edition", "2024", str(WRAPPER), "-o", str(wrapper)], cwd=ROOT)
        build = ["cargo", "build", "--quiet", "--release", "--locked", "--offline", "-p", "viewer"]
        # Rust flags of the caller replace or extend the ones of guests/.cargo/config.toml, which changes the image.
        env = {name: value for name, value in os.environ.items() if not name.upper().endswith("RUSTFLAGS")}
        run([*build, "--target-dir", str(temp)], cwd=GUESTS, env={**env, "RUSTC_WRAPPER": str(wrapper)})
        elf = temp / "riscv32im-unknown-none-elf" / "release" / "viewer"
        image = temp / "viewer.nak"
        pack = ["cargo", "run", "--quiet", "--locked", "--offline", "-p", "nak-pack", "--", "pack", str(elf)]
        run([*pack, "--key", str(SEED), "--out", str(image)], cwd=ROOT)
        return image.read_bytes()


def inflate(packed):
    return zlib.decompress(packed) if packed else b""


def run(command, cwd, env=None):
    subprocess.run(command, cwd=cwd, env=env, check=True)


if __name__ == "__main__":
    sys.exit(main())
