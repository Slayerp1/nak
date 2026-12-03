"""Writes nak-host/src/typed_address/tlds.rs again from the list of top-level domains that IANA publishes.

Run it before each release, so the address bar knows the top-level domains added since the last one.
"""

import re
import urllib.request
from pathlib import Path

SOURCE = "https://data.iana.org/TLD/tlds-alpha-by-domain.txt"
TARGET = Path(__file__).resolve().parent.parent / "nak-host" / "src" / "typed_address" / "tlds.rs"
LABEL = re.compile(r"[a-z0-9-]+")
HEADER = "// Written by scripts/update-tlds.py from the list of top-level domains of IANA, sorted by bytes for a binary search."


def main():
    with urllib.request.urlopen(SOURCE, timeout=30) as response:
        text = response.read().decode("ascii")
    names = {line.strip().lower() for line in text.splitlines() if line.strip() and not line.startswith("#")}
    for name in names:
        if not LABEL.fullmatch(name):
            raise SystemExit(f"the list holds the label {name!r}, outside a-z, 0-9 and -")
    names = sorted(names, key=lambda name: name.encode("ascii"))
    lines = [HEADER, f"pub(super) static TLDS: [&str; {len(names)}] = ["]
    lines += [f'    "{name}",' for name in names]
    lines.append("];")
    TARGET.write_text("\n".join(lines) + "\n", encoding="ascii", newline="\n")
    print(f"{len(names)} top-level domains written to {TARGET}")


if __name__ == "__main__":
    main()
