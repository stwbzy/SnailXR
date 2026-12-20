#!/usr/bin/env python3
"""Check relative links in tracked Markdown files.

Zero-dependency Python 3 script suitable for local runs and CI.
Strips fenced code blocks and inline code spans before parsing links,
ignores external URLs and pure #anchors, and reports broken relative targets.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Iterable
from urllib.parse import unquote

FENCE_OPEN_RE = re.compile(r"^[ ]{0,3}(`{3,}|~{3,})(.*)$")
REF_DEF_RE = re.compile(r"^[ ]{0,3}\[[^\]]+\]:[ \t]*(<[^>]+>|[^\s]+)")
SCHEME_RE = re.compile(r"^[a-zA-Z][a-zA-Z0-9+.-]*:")
IGNORED_DIRS = {".git", "target", "node_modules", ".gradle", "build"}


def get_repo_root() -> Path:
    try:
        out = subprocess.check_output(
            ["git", "rev-parse", "--show-toplevel"],
            stderr=subprocess.DEVNULL,
            text=True,
        )
        return Path(out.strip())
    except (subprocess.CalledProcessError, FileNotFoundError):
        return Path.cwd()


def list_markdown_files(repo_root: Path, explicit_files: list[str]) -> list[Path]:
    if explicit_files:
        return [
            (repo_root / f if not os.path.isabs(f) else Path(f)).resolve()
            for f in explicit_files
        ]

    try:
        out = subprocess.check_output(
            ["git", "-C", str(repo_root), "ls-files", "-z", "*.md"],
            stderr=subprocess.DEVNULL,
        )
        files = [
            (repo_root / rel).resolve()
            for rel in out.decode("utf-8", errors="replace").split("\0")
            if rel
        ]
        return [f for f in files if f.is_file()]
    except (subprocess.CalledProcessError, FileNotFoundError):
        found: list[Path] = []
        for dirpath, dirnames, filenames in os.walk(repo_root):
            dirnames[:] = [d for d in dirnames if d not in IGNORED_DIRS]
            for name in filenames:
                if name.lower().endswith(".md"):
                    found.append((Path(dirpath) / name).resolve())
        return sorted(found)


def strip_fenced_code_blocks(text: str) -> str:
    """Replace lines inside fenced code blocks with empty lines to preserve line numbers."""
    out_lines: list[str] = []
    in_fence = False
    fence_char = ""
    fence_len = 0

    for line in text.splitlines():
        if not in_fence:
            m = FENCE_OPEN_RE.match(line)
            if m:
                marker = m.group(1)
                info = m.group(2)
                # Backtick fences cannot contain backticks in the info string.
                if marker[0] == "~" or "`" not in info:
                    in_fence = True
                    fence_char = marker[0]
                    fence_len = len(marker)
                    out_lines.append("")
                    continue
            out_lines.append(line)
        else:
            stripped = line.lstrip(" ")
            if (
                len(line) - len(stripped) <= 3
                and stripped.startswith(fence_char * fence_len)
                and stripped.lstrip(fence_char).strip() == ""
            ):
                in_fence = False
            out_lines.append("")

    return "\n".join(out_lines)


def strip_inline_code(line: str) -> str:
    """Replace inline code spans with spaces to keep column structure without matching links."""
    result: list[str] = []
    i = 0
    n = len(line)
    while i < n:
        if line[i] == "\\":
            # Keep escaped character intact (except don't start code span on \`).
            result.append(line[i : i + 2])
            i += 2
            continue
        if line[i] == "`":
            j = i
            while j < n and line[j] == "`":
                j += 1
            tick_len = j - i
            # Search for matching closing backtick run of exact same length.
            k = j
            found_end = -1
            while k < n:
                if line[k] == "`":
                    m = k
                    while m < n and line[m] == "`":
                        m += 1
                    if m - k == tick_len:
                        found_end = m
                        break
                    k = m
                else:
                    k += 1
            if found_end != -1:
                result.append(" " * (found_end - i))
                i = found_end
                continue
            result.append(line[i:j])
            i = j
            continue
        result.append(line[i])
        i += 1
    return "".join(result)


def strip_html_comments(text: str) -> str:
    """Replace HTML comments with equivalent newlines to preserve line numbers."""
    def _repl(match: re.Match[str]) -> str:
        return "\n" * match.group(0).count("\n")

    return re.sub(r"<!--.*?-->", _repl, text, flags=re.DOTALL)


def extract_inline_targets(line: str) -> Iterable[str]:
    """Extract link/image destinations from inline Markdown links `[text](dest)` on a line."""
    i = 0
    n = len(line)
    while i < n:
        if line[i] == "\\":
            i += 2
            continue
        if line[i] == "]":
            if i + 1 < n and line[i + 1] == "(":
                pos = i + 2
                while pos < n and line[pos] in " \t":
                    pos += 1
                if pos >= n:
                    i += 1
                    continue
                if line[pos] == "<":
                    end = line.find(">", pos + 1)
                    if end != -1:
                        yield line[pos + 1 : end]
                        i = end + 1
                        continue
                else:
                    start = pos
                    paren_depth = 0
                    while pos < n:
                        ch = line[pos]
                        if ch == "\\" and pos + 1 < n:
                            pos += 2
                            continue
                        if ch == "(":
                            paren_depth += 1
                            pos += 1
                        elif ch == ")":
                            if paren_depth == 0:
                                break
                            paren_depth -= 1
                            pos += 1
                        elif ch in " \t":
                            break
                        else:
                            pos += 1
                    dest = line[start:pos]
                    if dest:
                        yield dest
                    i = pos
                    continue
        i += 1


def extract_links_with_lines(text: str) -> list[tuple[int, str]]:
    """Return list of (1-based line number, raw destination) tuples."""
    cleaned = strip_fenced_code_blocks(text)
    cleaned = strip_html_comments(cleaned)
    results: list[tuple[int, str]] = []

    for lineno, raw_line in enumerate(cleaned.splitlines(), start=1):
        line = strip_inline_code(raw_line)
        # Check reference-style link definitions: [id]: target
        m = REF_DEF_RE.match(line)
        if m:
            target = m.group(1)
            if target.startswith("<") and target.endswith(">"):
                target = target[1:-1]
            results.append((lineno, target))
        for dest in extract_inline_targets(line):
            results.append((lineno, dest))
        # Also check relative HTML <img src="..."> and <a href="..."> targets.
        for html_match in re.finditer(
            r"""<(?:img|a)\b[^>]*(?:src|href)=["']([^"']+)["']""", line, re.IGNORECASE
        ):
            results.append((lineno, html_match.group(1)))

    return results


def should_ignore(target: str) -> bool:
    t = target.strip()
    if not t or t.startswith("#"):
        return True
    if t.startswith("//"):
        return True
    if SCHEME_RE.match(t):
        return True
    return False


def resolve_target(md_file: Path, repo_root: Path, raw_target: str) -> Path | None:
    target = raw_target.strip()
    if should_ignore(target):
        return None
    # Strip fragment and query string.
    target = target.split("#", 1)[0].split("?", 1)[0]
    if not target:
        return None
    # Unescape Markdown backslash escapes in paths and URL-decode %XX sequences.
    target = re.sub(r"\\([()\[\] <>\\])", r"\1", target)
    target = unquote(target)
    if target.startswith("/"):
        return (repo_root / target.lstrip("/")).resolve()
    return (md_file.parent / target).resolve()


def main() -> int:
    parser = argparse.ArgumentParser(description="Check relative links in Markdown files.")
    parser.add_argument(
        "files",
        nargs="*",
        help="Optional specific Markdown files to check (defaults to git ls-files '*.md').",
    )
    parser.add_argument(
        "--exclude",
        action="append",
        default=[],
        help="Relative path or glob prefix to exclude from checking (repeatable).",
    )
    args = parser.parse_args()

    repo_root = get_repo_root()
    files = list_markdown_files(repo_root, args.files)
    excluded = {e.lstrip("./") for e in args.exclude}

    files_checked = 0
    links_checked = 0
    broken: list[tuple[str, int, str]] = []

    for md_file in files:
        try:
            rel_path = md_file.relative_to(repo_root).as_posix()
        except ValueError:
            rel_path = str(md_file)

        if rel_path in excluded:
            continue

        files_checked += 1
        try:
            content = md_file.read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            broken.append((rel_path, 0, f"<unreadable: {exc}>"))
            continue

        for lineno, raw_target in extract_links_with_lines(content):
            resolved = resolve_target(md_file, repo_root, raw_target)
            if resolved is None:
                continue
            links_checked += 1
            if not resolved.exists():
                broken.append((rel_path, lineno, raw_target))

    if broken:
        for rel_path, lineno, target in broken:
            print(f"{rel_path}:{lineno}: broken link -> {target}", file=sys.stderr)
        print(
            f"\nFound {len(broken)} broken link(s) across {files_checked} file(s) ({links_checked} relative link(s) checked).",
            file=sys.stderr,
        )
        return 1

    print(f"OK: checked {links_checked} relative link(s) across {files_checked} Markdown file(s); 0 broken.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
