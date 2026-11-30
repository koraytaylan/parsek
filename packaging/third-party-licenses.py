#!/usr/bin/env python3
"""Write a THIRD-PARTY-LICENSES file for the crates that end up in the binaries.

    python3 packaging/third-party-licenses.py --out dist/THIRD-PARTY-LICENSES \
        [--target x86_64-unknown-linux-gnu]

The dependency set comes from ``cargo metadata`` (no extra cargo plugin): the
normal-dependency closure of the shipped binaries (``parsek`` and
``parsek-cli``), restricted to ``--target`` when given, minus workspace
members and procedural macros (they run at build time and are not shipped).
Licence texts are read from the unpacked crate sources, so run it after
``cargo fetch`` or any build. Identical texts are printed once, followed by
the crates they apply to. Standard library only.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

LICENSE_PREFIXES = ("license", "licence", "copying", "notice", "unlicense")
# Skips look-alikes such as cmake/license.cmake in vendored trees.
LICENSE_SUFFIXES = {"", ".txt", ".md", ".rst", ".mit", ".apache", ".bsd"}
ROOTS = ("parsek", "parsek-cli")
# Vendored C/C++ trees (llama.cpp, ggml, ...) carry their own licence files.
VENDORED_DEPTH = 2


def cargo_metadata(manifest: Path, target: str | None) -> dict:
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked", "--manifest-path", str(manifest)]
    if target:
        cmd += ["--filter-platform", target]
    # cargo writes UTF-8; Python would otherwise decode with the locale's code
    # page, which on Windows cannot represent every author name.
    result = subprocess.run(cmd, check=True, capture_output=True, encoding="utf-8")
    return json.loads(result.stdout)


def shipped_packages(meta: dict, roots: tuple[str, ...]) -> list[dict]:
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    members = set(meta["workspace_members"])
    start = [pid for pid in members if packages[pid]["name"] in roots]
    if not start:
        raise SystemExit(f"none of the root packages {roots} exist in the workspace")
    seen: set[str] = set()
    stack = list(start)
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    shipped = []
    for pid in seen - members:
        pkg = packages[pid]
        if all("proc-macro" in t["kind"] for t in pkg["targets"]):
            continue
        shipped.append(pkg)
    return sorted(shipped, key=lambda p: (p["name"], p["version"]))


def licence_files(pkg: dict) -> list[Path]:
    root = Path(pkg["manifest_path"]).parent
    depth = VENDORED_DEPTH if "-sys" in pkg["name"] else 0
    found: list[Path] = []

    def walk(directory: Path, level: int) -> None:
        for entry in sorted(directory.iterdir()):
            if (
                entry.is_file()
                and entry.name.lower().startswith(LICENSE_PREFIXES)
                and entry.suffix.lower() in LICENSE_SUFFIXES
            ):
                found.append(entry)
            elif entry.is_dir() and level < depth and not entry.name.startswith("."):
                walk(entry, level + 1)

    if root.is_dir():
        walk(root, 0)
    return found


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--target")
    parser.add_argument("--manifest-path", type=Path, default=Path(__file__).resolve().parent.parent / "Cargo.toml")
    parser.add_argument("--roots", default=",".join(ROOTS), help="comma-separated root package names")
    args = parser.parse_args()

    meta = cargo_metadata(args.manifest_path, args.target)
    packages = shipped_packages(meta, tuple(args.roots.split(",")))

    texts: dict[str, list[str]] = defaultdict(list)  # text -> "name version" users
    missing: list[str] = []
    for pkg in packages:
        ident = f"{pkg['name']} {pkg['version']}"
        files = licence_files(pkg)
        if not files:
            missing.append(ident)
        for path in files:
            text = path.read_text(encoding="utf-8", errors="replace").strip()
            if text and ident not in texts[text]:
                texts[text].append(ident)

    lines = [
        "THIRD-PARTY LICENSES",
        "====================",
        "",
        "Parsek itself is licensed under MIT OR Apache-2.0 (see LICENSE-MIT and",
        "LICENSE-APACHE). It includes the third-party Rust crates listed below,",
        "each under its own licence.",
        "",
        "Crates",
        "------",
        "",
    ]
    for pkg in packages:
        lines.append(f"* {pkg['name']} {pkg['version']} - {pkg.get('license') or 'see licence text'}")
        if pkg.get("repository"):
            lines.append(f"  {pkg['repository']}")
    if missing:
        lines += [
            "",
            "These crates do not ship a licence file; their licence is the SPDX",
            "expression given above, and the text is available from the repository:",
            "  " + ", ".join(missing),
        ]
    lines += ["", "Licence texts", "-------------"]
    for text, users in sorted(texts.items(), key=lambda item: item[1][0]):
        lines += ["", "=" * 78, "Applies to: " + ", ".join(users), "=" * 78, "", text]
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(lines) + "\n")
    print(f"wrote {args.out}: {len(packages)} crates, {len(texts)} distinct licence texts", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
