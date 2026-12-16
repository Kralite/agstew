#!/usr/bin/env python3
"""Print a release body whose notes are the English CHANGELOG.md section.

usage: release-notes.py <dist-manifest.json> [<body file>]

dist takes the changelog for the release body from whichever of CHANGELOG.md /
CHANGELOG_zh.md it finds first in the repository root (directory order differs between
machines). This keeps dist's body (install instructions, download table) and swaps its notes
for the `## <version>` section of CHANGELOG.md. The body defaults to the manifest's
`announcement_github_body`. Run from the repository root.
"""
from __future__ import annotations  # `str | None` on Python 3.9 (macOS's /usr/bin/python3)

import json
import re
import sys


def section(changelog: str, version: str) -> str | None:
    lines = changelog.splitlines()
    out, inside = [], False
    for line in lines:
        if re.match(r"^## ", line):
            if inside:
                break
            inside = re.match(rf"^## \[?v?{re.escape(version)}\]?(\s|$)", line) is not None
            continue
        if inside:
            out.append(line)
    text = "\n".join(out).strip()
    return text or None


def main() -> int:
    if len(sys.argv) not in (2, 3):
        print(__doc__, file=sys.stderr)
        return 2
    manifest = json.load(open(sys.argv[1], encoding="utf-8"))
    body = (
        open(sys.argv[2], encoding="utf-8").read().rstrip("\n")
        if len(sys.argv) == 3
        else manifest["announcement_github_body"]
    )
    version = manifest["releases"][0]["app_version"]
    old = (manifest.get("announcement_changelog") or "").strip()
    new = section(open("CHANGELOG.md", encoding="utf-8").read(), version)
    if new is None:
        print(f"release-notes: CHANGELOG.md has no `## {version}` section", file=sys.stderr)
        return 1
    if old and old != new:
        if old not in body:
            print("release-notes: dist's changelog text is not in the body", file=sys.stderr)
            return 1
        body = body.replace(old, new, 1)
    elif not old:
        print("release-notes: dist found no changelog; prepending CHANGELOG.md", file=sys.stderr)
        body = f"## Release Notes\n\n{new}\n\n{body}"
    print(body)
    return 0


if __name__ == "__main__":
    sys.exit(main())
