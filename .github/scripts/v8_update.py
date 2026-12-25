"""The mechanical half of "Updating V8" in docs/development.md, for .github/workflows/v8-update.yml.

    v8_update.py find             the newest release and its hashes, if there is a newer one
    v8_update.py apply V WIN LIN  writes version V and those hashes into the files

`find` prints `name=value` lines (what $GITHUB_OUTPUT takes): current, version (empty: up to
date), windows, linux. Only Python's standard library is used, and what comes from the
network is checked to be a version number or a hash before anything else sees it.
"""

import json
import os
import re
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
VERSION = re.compile(r"[0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6}")
HASH = re.compile(r"[0-9a-f]{64}")
FILES = {
    "windows": "rusty_v8_release_x86_64-pc-windows-msvc.lib.gz",
    "linux": "librusty_v8_release_x86_64-unknown-linux-gnu.a.gz",
}


def fetch(url, headers=None):
    request = urllib.request.Request(url, headers={"User-Agent": "v8-update", **(headers or {})})
    with urllib.request.urlopen(request, timeout=60) as r:
        return r.read().decode()


def number(version):
    return tuple(int(p) for p in version.split("."))


def pinned():
    return re.search(r'^v8 = "=([0-9.]+)"\r?$', (ROOT / "Cargo.toml").read_text(encoding="utf-8"), re.M)[1]


def newest(index):
    """The highest version in a crates.io index file that is neither withdrawn nor a trial."""
    releases = [json.loads(line) for line in index.splitlines() if line.strip()]
    return max((r["vers"] for r in releases if not r["yanked"] and VERSION.fullmatch(r["vers"])), key=number)


def hashes(version):
    token = os.environ.get("GITHUB_TOKEN")
    release = json.loads(
        fetch(
            f"https://api.github.com/repos/denoland/rusty_v8/releases/tags/v{version}",
            {"Authorization": f"Bearer {token}"} if token else None,
        )
    )
    digests = {a["name"]: a.get("digest") or "" for a in release["assets"]}
    found = {}
    for system, name in FILES.items():
        found[system] = digests.get(name, "").removeprefix("sha256:")
        if not HASH.fullmatch(found[system]):
            sys.exit(f"v{version} has no published SHA-256 for {name}")
    return found


def find():
    current, version = pinned(), newest(fetch("https://index.crates.io/2/v8"))
    print(f"current={current}")
    if number(version) <= number(current):
        print("version=")
        return
    print(f"version={version}")
    for system, value in hashes(version).items():
        print(f"{system}={value}")


def replace(path, pattern, new):
    """Puts `new` between the pattern's two groups. Exactly one place may match."""
    with open(ROOT / path, encoding="utf-8", newline="") as f:
        text = f.read()
    text, n = re.subn(pattern, lambda m: m[1] + new + m[2], text, flags=re.M)
    if n != 1:
        sys.exit(f"{path}: {n} places to change, not 1")
    with open(ROOT / path, "w", encoding="utf-8", newline="") as f:
        f.write(text)


def apply(version, windows, linux):
    if not (VERSION.fullmatch(version) and HASH.fullmatch(windows) and HASH.fullmatch(linux)):
        sys.exit("not a version and two hashes")
    replace("Cargo.toml", r'^(v8 = "=)[0-9.]+(")', version)
    replace(".cargo/config.toml", r'^(RUSTY_V8_ARCHIVE_SHA256 = ")[0-9a-f]{64}(")', windows)
    replace(".github/v8-linux.sha256", r"\A()[0-9a-f]{64}(\s*)\Z", linux)


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["find"]:
            find()
        case ["apply", version, windows, linux]:
            apply(version, windows, linux)
        case _:
            sys.exit(__doc__)
