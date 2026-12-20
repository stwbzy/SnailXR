#!/usr/bin/env python3
"""Unit tests for extract-changelog.py."""

import importlib.util
import sys
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).with_name("extract-changelog.py")
spec = importlib.util.spec_from_file_location("extract_changelog", MODULE_PATH)
assert spec and spec.loader
mod = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = mod
spec.loader.exec_module(mod)


SAMPLE = """# Changelog

## [Unreleased]

- Future item

## [0.2.0] - 2026-12-20

### Fixed
- Fixed CI formatting.
- Fixed AUR PKGBUILD.

---

## [0.1.0-alpha.1] - 2026-11-01

### Added
- Initial release.
"""


class ExtractChangelogTests(unittest.TestCase):
    def test_extracts_bracketed_version_with_date_and_trims_rule(self) -> None:
        body = mod.extract_section(SAMPLE, "0.2.0")
        self.assertEqual(
            body,
            "### Fixed\n- Fixed CI formatting.\n- Fixed AUR PKGBUILD.\n",
        )

    def test_accepts_v_prefix(self) -> None:
        self.assertEqual(mod.extract_section(SAMPLE, "v0.2.0"), mod.extract_section(SAMPLE, "0.2.0"))

    def test_extracts_prerelease_at_eof(self) -> None:
        self.assertEqual(
            mod.extract_section(SAMPLE, "0.1.0-alpha.1"),
            "### Added\n- Initial release.\n",
        )

    def test_does_not_prefix_match_version(self) -> None:
        self.assertIsNone(mod.extract_section(SAMPLE, "0.1.0"))

    def test_missing_version_returns_none(self) -> None:
        self.assertIsNone(mod.extract_section(SAMPLE, "9.9.9"))

    def test_empty_section_returns_none(self) -> None:
        empty = "## [0.3.0] - 2027-01-01\n\n---\n\n## [0.2.0]\n- Note\n"
        self.assertIsNone(mod.extract_section(empty, "0.3.0"))

    def test_plain_heading_without_brackets(self) -> None:
        plain = "## v1.2.3 - 2027-02-02\n\n- Works.\n"
        self.assertEqual(mod.extract_section(plain, "1.2.3"), "- Works.\n")


if __name__ == "__main__":
    unittest.main()
