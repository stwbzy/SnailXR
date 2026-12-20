#!/usr/bin/env python3
"""Extract a version's release notes section from a Keep-a-Changelog file.

Usage: extract-changelog.py <CHANGELOG.md> <version>

Matches headings such as:
  ## [0.2.0] - 2026-12-20
  ## [v0.2.0]
  ## 0.2.0 - 2026-12-20
  ## v0.2.0
Prints the section body to stdout and exits 0. Exits 1 if the file or section
is missing.
"""

import re
import sys
from pathlib import Path


def extract_section(text: str, version: str) -> str | None:
    """Return the markdown body for `version`, or None if not found."""
    target = version.lstrip("v")
    heading_re = re.compile(
        r"^##\s+\[?v?(?P<ver>[^\]\s]+)\]?(?:\s.*)?$"
    )
    next_heading_re = re.compile(r"^##\s+")

    lines = text.splitlines()
    start = None
    for idx, line in enumerate(lines):
        m = heading_re.match(line.strip())
        if m and m.group("ver") == target:
            start = idx + 1
            break

    if start is None:
        return None

    end = len(lines)
    for idx in range(start, len(lines)):
        if next_heading_re.match(lines[idx]):
            end = idx
            break

    section = lines[start:end]
    while section and (not section[0].strip()):
        section.pop(0)
    while section and (not section[-1].strip() or section[-1].strip() == "---"):
        section.pop()

    if not section:
        return None
    return "\n".join(section) + "\n"


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(f"usage: {argv[0]} <CHANGELOG.md> <version>", file=sys.stderr)
        return 2

    changelog_path = Path(argv[1])
    version = argv[2]
    if not changelog_path.is_file():
        print(f"extract-changelog: file not found: {changelog_path}", file=sys.stderr)
        return 1

    body = extract_section(changelog_path.read_text(encoding="utf-8"), version)
    if body is None:
        print(
            f"extract-changelog: no section for version '{version}' in {changelog_path}",
            file=sys.stderr,
        )
        return 1

    sys.stdout.write(body)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
