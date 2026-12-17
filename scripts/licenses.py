import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "THIRD_PARTY_LICENSES"
# Each workspace manifest with the shipped release packages and their target triples (nak embeds the viewer).
WORKSPACES = (
    ("Cargo.toml", ("nak-host", "nakd", "nak-pack"), ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu")),
    ("guests/Cargo.toml", ("viewer",), ("riscv32im-unknown-none-elf",)),
)
COPYRIGHT_LINE = re.compile(r"^\W*(Copyright\s+(\([cC]\)|©|\[?\d)|©\s*\d|\([cC]\)\s*\d)")
TEMPLATE_COPYRIGHT = re.compile(r"\[yyyy\]|\{yyyy\}|<year>|\[year\]", re.IGNORECASE)
TITLE_LINE = re.compile(r"^\s*(the\s+)?(mit|isc)\s+licen[cs]e(\s*\((mit|isc)\))?\s*$", re.IGNORECASE)
TERMS_END = "END OF TERMS AND CONDITIONS"
HEADING = "Licenses of the third-party crates linked into nak, nakd and nak-pack"
RULE = "-" * 80


def main():
    parser = argparse.ArgumentParser(description="Write THIRD_PARTY_LICENSES from Cargo.lock with cargo-about.")
    parser.add_argument("--check", action="store_true", help="fail when the file differs from Cargo.lock")
    args = parser.parse_args()
    text = format_notices(collect_licenses(collect_linked_crates()))
    if args.check:
        if OUTPUT.read_text(encoding="utf-8") != text:
            print(f"{OUTPUT.name} differs from Cargo.lock; run scripts/licenses.py", file=sys.stderr)
            return 1
        return 0
    OUTPUT.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {OUTPUT}")
    return 0


def collect_linked_crates():
    linked = set()
    for manifest, packages, targets in WORKSPACES:
        for target in targets:
            command = ["cargo", "tree", "--manifest-path", manifest, "--frozen", "-e", "normal,no-proc-macro"]
            command += ["--target", target, "--prefix", "none", "-f", "{p}"]
            command += [argument for package in packages for argument in ("-p", package)]
            for line in run(command).splitlines():
                fields = line.split()
                if len(fields) >= 2 and fields[1].startswith("v"):
                    linked.add((fields[0], fields[1][1:]))
    members = {(package, version) for package, version in linked if is_workspace_path(package)}
    return linked - members


def read_licenses(manifest):
    command = ["cargo", "about", "generate", "--manifest-path", manifest, "--config", "about.toml"]
    return json.loads(run([*command, "--workspace", "--frozen", "--fail", "--format", "json"]))["licenses"]


def collect_licenses(linked):
    groups = {}
    covered = set()
    for license in (license for manifest, _, _ in WORKSPACES for license in read_licenses(manifest)):
        users = {(user["crate"]["name"], user["crate"]["version"]) for user in license["used_by"]}
        users &= linked
        if not users:
            continue
        covered |= users
        body, copyrights = split_copyrights(license["text"])
        key = (license["id"], " ".join(body.split()))
        group = groups.setdefault(key, {"name": license["name"], "id": license["id"], "bodies": set(), "crates": {}})
        group["bodies"].add(body)
        for user in users:
            group["crates"].setdefault(user, set()).update(copyrights)
    missing = linked - covered
    if missing:
        names = ", ".join(f"{name} {version}" for name, version in sorted(missing))
        raise SystemExit(f"cargo-about found no license for {names}")
    for group in groups.values():
        group["body"] = min(group["bodies"])
    return [groups[key] for key in sorted(groups, key=lambda key: (-len(groups[key]["crates"]), key))]


def format_notices(groups):
    lines = [HEADING, ""]
    for group in groups:
        lines += [RULE, "", f"{group['name']} ({group['id']})", ""]
        for (name, version), copyrights in sorted(group["crates"].items()):
            lines.append(f"{name} {version}")
            lines += [f"    {copyright}" for copyright in sorted(copyrights)]
        lines += ["", group["body"], ""]
    return "\n".join(lines).rstrip() + "\n"


def split_copyrights(text):
    text = text.replace("\r\n", "\n")
    copyrights = {" ".join(line.split()) for line in text.splitlines() if is_copyright(line)}
    end = text.find(TERMS_END)
    terms = text if end < 0 else text[: end + len(TERMS_END)]
    body = [line.rstrip() for line in terms.splitlines() if not is_copyright(line) and not TITLE_LINE.match(line)]
    return "\n".join(body).strip("\n"), copyrights


def is_copyright(line):
    return bool(COPYRIGHT_LINE.match(line)) and not TEMPLATE_COPYRIGHT.search(line)


def is_workspace_path(package):
    return any((ROOT / folder / package / "Cargo.toml").is_file() for folder in ("", "guests"))


def run(command):
    return subprocess.run(command, cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8").stdout


if __name__ == "__main__":
    sys.exit(main())
