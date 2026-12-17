import argparse
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACKAGES = ("nak-host", "nakd", "nak-pack")
BINARIES = ("nak", "nakd", "nak-pack")
RELEASE_TARGETS = ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu")
ARCHIVE_DOCS = (
    "README.md",
    "CHANGELOG.md",
    "LICENSE",
    "THIRD_PARTY_LICENSES",
    "licenses/MPL-2.0",
    "licenses/MIT",
    "licenses/Apache-2.0",
)
STATIC_CRT_TARGET_SUFFIX = "windows-msvc"
STATIC_CRT_FLAG = "-Ctarget-feature=+crt-static"
CRT_DLL_NAME = b"vcruntime140"
SHORT_COMMIT_LENGTH = 8
TEST_SEAM_PREFIX = b"NAK_E2E_"
CONTEXT_BYTES = 120
ZLIB_LEVEL = 9
EXECUTABLE_MODE = 0o755
FILE_MODE = 0o644
REGULAR_FILE = 0o100000
ZIP_EPOCH = 315532800
RELEASE_HEADING = re.compile(r"^## v(\d+\.\d+\.\d+) \((\d{4}-\d{2}-\d{2})\)$")
WORKSPACE_VERSION = re.compile(r'^\[workspace\.package\]$(?:\n(?!\[).*)*?\nversion = "([^"]+)"$', re.MULTILINE)


def main():
    parser = argparse.ArgumentParser(description="Release builds of nak, nakd and nak-pack.")
    commands = parser.add_subparsers(dest="command", required=True)
    build = commands.add_parser("build", help="build the three binaries with local paths remapped")
    build.add_argument("--target", required=True)
    build.add_argument("--tagged", action="store_true", help="set the update target and the release date")
    check = commands.add_parser("check-paths", help="fail when a file holds a path of this machine")
    check.add_argument("--target", help="add nak, nakd and nak-pack of this target")
    check.add_argument("files", nargs="*", type=Path)
    seams = commands.add_parser("check-test-seams", help="fail when a file holds the test seams of the e2e-test feature")
    seams.add_argument("--target", help="add nak, nakd and nak-pack of this target")
    seams.add_argument("files", nargs="*", type=Path)
    runtime = commands.add_parser("check-runtime", help="fail when a file needs the Visual C++ runtime DLL")
    runtime.add_argument("--target", help="add nak, nakd and nak-pack of this target")
    runtime.add_argument("files", nargs="*", type=Path)
    package =commands.add_parser("package", help="write the archive and the .zlib of one target")
    package.add_argument("--target", required=True)
    package.add_argument("--label", required=True)
    package.add_argument("--out", required=True, type=Path)
    guests = commands.add_parser("guests", help="build and sign the guests with a key that is discarded")
    guests.add_argument("--label", required=True)
    guests.add_argument("--out", required=True, type=Path)
    notes = commands.add_parser("notes", help="write the changelog section of the workspace version")
    notes.add_argument("--tag")
    notes.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    try:
        if args.command == "build":
            build_binaries(args.target, args.tagged)
        elif args.command == "check-paths":
            return check_paths(args.files + list_target_binaries(args.target))
        elif args.command == "check-test-seams":
            return check_test_seams(args.files + list_target_binaries(args.target))
        elif args.command == "check-runtime":
            return check_runtime(args.files + list_target_binaries(args.target))
        elif args.command == "package":
            write_package(args.target, args.label, args.out)
        elif args.command == "guests":
            write_guests(args.label, args.out)
        else:
            write_notes(args.tag, args.out)
    except ReleaseError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


class ReleaseError(Exception):
    pass


def format_archive_name(label, target):
    return f"nak-{label}-{target}" + (".zip" if "windows" in target else ".tar.gz")


def format_update_name(target):
    return f"nak-{target}.zlib"


def format_guests_name(label):
    return f"nak-guests-{label}.zip"


def list_release_assets(label):
    names = [format_guests_name(label)]
    for target in RELEASE_TARGETS:
        names += [format_archive_name(label, target), format_update_name(target)]
    return sorted(names)


def cut_changelog_section(text, version):
    lines = text.splitlines()
    start = None
    for index, line in enumerate(lines):
        match = RELEASE_HEADING.match(line)
        if start is None and match and match.group(1) == version:
            start = index + 1
        elif start is not None and match:
            return "\n".join(lines[start:index]).strip() + "\n"
    if start is None:
        raise ReleaseError(f"CHANGELOG.md does not hold a section for v{version}")
    return "\n".join(lines[start:]).strip() + "\n"


def build_binaries(target, tagged):
    env = dict(os.environ)
    flags = read_existing_rustflags(env)
    for path, name in sorted(find_remaps().items(), key=lambda item: len(str(item[0]))):
        flags.append(f"--remap-path-prefix={path}={name}")
    if target.endswith(STATIC_CRT_TARGET_SUFFIX):
        flags.append(STATIC_CRT_FLAG)
    env.pop("RUSTFLAGS", None)
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    if tagged:
        version, date = read_release_heading(read_workspace_version())
        env["NAK_UPDATE_TARGET"] = target
        env["NAK_RELEASE_DATE"] = date
        env.pop("NAK_COMMIT", None)
        print(f"release {version} of {date} for {target}")
    else:
        commit = capture(["git", "rev-parse", f"--short={SHORT_COMMIT_LENGTH}", "HEAD"]).strip()
        env["NAK_COMMIT"] = commit
        env.pop("NAK_RELEASE_DATE", None)
        env.pop("NAK_UPDATE_TARGET", None)
        print(f"dev build of {commit} for {target}")
    for flag in flags:
        print(f"rustflag {flag}")
    command = ["cargo", "build", "--release", "--locked", "--offline", "--target", target]
    for package in PACKAGES:
        command += ["-p", package]
    run(command, env=env)


def check_paths(files):
    if not files:
        raise ReleaseError("check-paths needs a file or --target")
    prefixes = find_check_prefixes()
    for name, path in prefixes.items():
        print(f"looking for the {name} {path}")
    failures = 0
    for file in files:
        data = file.read_bytes().lower()
        hits = find_path_hits(data, prefixes)
        for name, text in hits:
            print(f"{file}: {name} in {text}")
        print(f"{file}: {len(hits)} local path(s)")
        failures += len(hits)
    return 1 if failures else 0


def check_test_seams(files):
    if not files:
        raise ReleaseError("check-test-seams needs a file or --target")
    failures = 0
    for file in files:
        data = file.read_bytes()
        hits = []
        start = data.find(TEST_SEAM_PREFIX)
        while start != -1:
            hits.append(read_context(data, start))
            start = data.find(TEST_SEAM_PREFIX, start + len(TEST_SEAM_PREFIX))
        for text in hits:
            print(f"{file}: test seam {text}")
        print(f"{file}: {len(hits)} string(s) of the e2e-test feature")
        failures += len(hits)
    return 1 if failures else 0


def check_runtime(files):
    if not files:
        raise ReleaseError("check-runtime needs a file or --target")
    failures = 0
    for file in files:
        start = file.read_bytes().lower().find(CRT_DLL_NAME)
        if start == -1:
            print(f"{file}: the C runtime is linked in")
        else:
            print(f"{file}: needs {CRT_DLL_NAME.decode()}.dll, which a clean Windows does not have")
            failures += 1
    return 1 if failures else 0


def write_package(target, label, out):
    out.mkdir(parents=True, exist_ok=True)
    binaries = list_target_binaries(target)
    folder = f"nak-{label}-{target}"
    entries = [(path, path.name, True) for path in binaries]
    entries += [(ROOT / name, name, False) for name in ARCHIVE_DOCS]
    mtime = read_commit_time()
    archive = out / format_archive_name(label, target)
    if "windows" in target:
        write_zip(archive, folder, entries, mtime)
    else:
        write_tar(archive, folder, entries, mtime)
    print(f"wrote {archive}")
    compressed = out / format_update_name(target)
    compressed.write_bytes(zlib.compress(binaries[0].read_bytes(), ZLIB_LEVEL))
    print(f"wrote {compressed}")


def write_guests(label, out):
    out.mkdir(parents=True, exist_ok=True)
    guests = ROOT / "guests"
    run(["cargo", "build", "--release", "--locked", "--offline"], cwd=guests)
    run(["cargo", "build", "--release", "--locked", "--offline", "-p", "nak-pack"])
    suffix = ".exe" if os.name == "nt" else ""
    nak_pack = read_target_dir() / "release" / f"nak-pack{suffix}"
    metadata = read_metadata(guests)
    elf_dir = Path(metadata["target_directory"]) / "riscv32im-unknown-none-elf" / "release"
    left_out = [(guests / name).resolve() for name in ("fixtures", "viewer")]
    names = sorted(
        target["name"]
        for package in metadata["packages"]
        if not any(Path(package["manifest_path"]).resolve().is_relative_to(folder) for folder in left_out)
        for target in package["targets"]
        if "bin" in target["kind"]
    )
    archive = out / format_guests_name(label)
    with tempfile.TemporaryDirectory() as temp:
        key = Path(temp) / "release.key"
        run([str(nak_pack), "keygen", str(key)])
        for name in names:
            run([str(nak_pack), "pack", str(elf_dir / name), "--key", str(key), "--out", str(Path(temp) / f"{name}.nak")])
        key.unlink()
        packed = sorted(path for path in Path(temp).iterdir() if path.suffix in (".nak", ".sym"))
        write_zip(archive, f"nak-guests-{label}", [(path, path.name, False) for path in packed], read_commit_time())
    print(f"wrote {archive} with {len(names)} guests")


def write_notes(tag, out):
    version = read_workspace_version()
    if tag is not None and tag != f"v{version}":
        raise ReleaseError(f"tag {tag} differs from the workspace version {version}")
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    out.write_text(cut_changelog_section(text, version), encoding="utf-8", newline="\n")
    print(f"wrote the section of v{version} to {out}")


def list_target_binaries(target):
    if target is None:
        return []
    binary_dir = read_target_dir() / target / "release"
    suffix = ".exe" if "windows" in target else ""
    return [binary_dir / f"{name}{suffix}" for name in BINARIES]


def read_existing_rustflags(env):
    encoded = env.get("CARGO_ENCODED_RUSTFLAGS")
    if encoded:
        return encoded.split("\x1f")
    return env.get("RUSTFLAGS", "").split()


def find_remaps():
    return {ROOT: "nak", find_cargo_home(): "cargo", find_sysroot(): "rustc"}


def find_check_prefixes():
    return {
        "workspace": ROOT,
        "cargo home": find_cargo_home(),
        "rustc sysroot": find_sysroot(),
        "target folder": read_target_dir(),
        "home folder": Path.home(),
    }


def find_path_hits(data, prefixes):
    longest = {}
    for name, path in prefixes.items():
        for needle in build_needles(path):
            start = data.find(needle)
            while start != -1:
                if len(needle) > longest.get(start, (0, ""))[0]:
                    longest[start] = (len(needle), name, read_context(data, start))
                start = data.find(needle, start + len(needle))
    return [(name, text) for _, (_, name, text) in sorted(longest.items())]


def build_needles(path):
    text = str(path).lower().rstrip("\\/")
    forms = {text.replace("/", "\\"), text.replace("\\", "/")}
    return [form.encode() for form in sorted(forms)]


def read_context(data, start):
    end = start
    while end < len(data) and end - start < CONTEXT_BYTES and 0x20 <= data[end] < 0x7F:
        end += 1
    return data[start:end].decode()


def find_cargo_home():
    home = os.environ.get("CARGO_HOME")
    return Path(home).resolve() if home else Path.home() / ".cargo"


def find_sysroot():
    return Path(capture(["rustc", "--print", "sysroot"]).strip())


def read_target_dir():
    return Path(read_metadata(ROOT)["target_directory"])


def read_metadata(cwd):
    return json.loads(capture(["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"], cwd=cwd))


def read_workspace_version():
    match = WORKSPACE_VERSION.search((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    if match is None:
        raise ReleaseError("Cargo.toml does not hold a version under [workspace.package]")
    return match.group(1)


def read_release_heading(version):
    for line in read_changelog_lines():
        match = RELEASE_HEADING.match(line)
        if match and match.group(1) == version:
            return match.group(1), match.group(2)
    raise ReleaseError(f"CHANGELOG.md does not hold a section for v{version}")


def read_changelog_lines():
    return (ROOT / "CHANGELOG.md").read_text(encoding="utf-8").splitlines()


def read_commit_time():
    return int(capture(["git", "log", "-1", "--format=%ct"]).strip())


def write_zip(archive, folder, entries, mtime):
    stamp = tuple(time.gmtime(max(mtime, ZIP_EPOCH))[:6])
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as output:
        for path, name, executable in entries:
            info = zipfile.ZipInfo(f"{folder}/{name}", date_time=stamp)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = ((EXECUTABLE_MODE if executable else FILE_MODE) | REGULAR_FILE) << 16
            output.writestr(info, path.read_bytes())


def write_tar(archive, folder, entries, mtime):
    with tarfile.open(archive, "w:gz", compresslevel=9) as output:
        for path, name, executable in entries:
            info = tarfile.TarInfo(f"{folder}/{name}")
            info.size = path.stat().st_size
            info.mtime = mtime
            info.mode = EXECUTABLE_MODE if executable else FILE_MODE
            with open(path, "rb") as source:
                output.addfile(info, source)


def run(command, cwd=ROOT, env=None):
    print("+ " + " ".join(command), flush=True)
    if subprocess.run(command, cwd=cwd, env=env).returncode != 0:
        raise ReleaseError(f"{command[0]} {command[1]} failed")


def capture(command, cwd=ROOT):
    result = subprocess.run(command, cwd=cwd, capture_output=True, text=True)
    if result.returncode != 0:
        raise ReleaseError(f"{' '.join(command)} failed: {result.stderr.strip()}")
    return result.stdout


if __name__ == "__main__":
    sys.exit(main())
