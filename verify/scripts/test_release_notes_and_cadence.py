#!/usr/bin/env python3
"""Unit tests for v2.0 release notes extraction and release cadence gating.

Run:
  python3 -m unittest verify/scripts/test_release_notes_and_cadence.py -v
"""

from __future__ import annotations

import datetime as dt
import importlib.util
import pathlib
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]


def load_module(name: str, rel_path: str):
    path = REPO_ROOT / rel_path
    spec = importlib.util.spec_from_file_location(name, str(path))
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


extractor = load_module("extract_release_notes", "scripts/extract-release-notes.py")
cadence = load_module("release_cadence_check", "scripts/release-cadence-check.py")

SAMPLE_CHANGELOG = """# Changelog

## [Unreleased]

## [2.0.0] - 2026-12-15

Major release introducing Kinetic dual-plane engine and canonical .git/arks layout.

### Added

- **Kinetic Engine (`crates/arks-kinetic`):** dual-plane workspace and revset engine.

## [1.3.0] - 2026-11-29

Prior 1.x release baseline.
"""

SAMPLE_CARGO_TOML = """[workspace]
members = ["crates/arks"]

[workspace.package]
version = "2.0.0"
rust-version = "1.88"
"""


class TestV2ReleaseNotesAndCadence(unittest.TestCase):
    def setUp(self) -> None:
        self.policy = cadence.load_release_policy()
        self.now = dt.datetime(2026, 12, 20, 12, 0, tzinfo=dt.timezone.utc)

    def test_extracts_live_v2_latest_changelog(self) -> None:
        live_cl = (REPO_ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
        notes, meta = extractor.render_release_notes(live_cl, latest=True)
        self.assertTrue(meta["tag"].startswith("v"))
        self.assertIn("### Supply Chain & Distribution", notes)
        self.assertFalse(extractor.is_boilerplate_release_notes(notes))

    def test_rejects_placeholder_and_hangul_sections(self) -> None:
        bad_todo = "# Changelog\n\n## [2.0.0] - 2026-12-15\n\n### Added\n- TODO fill in release notes before tagging.\n"
        with self.assertRaises(ValueError):
            extractor.render_release_notes(bad_todo, tag="v2.0.0")

        bad_hangul = (
            "# Changelog\n\n## [2.0.0] - 2026-12-15\n\n### Added\n"
            "- \ud55c\uae00 text must fail closed under english-only rule (minimum length padding).\n"
        )
        with self.assertRaises(ValueError):
            extractor.render_release_notes(bad_hangul, tag="v2.0.0")

    def test_scheduled_enforces_7_day_cooldown_and_product_changes(self) -> None:
        too_soon = cadence.evaluate_release_cadence(
            tag="v2.0.0",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="scheduled",
            previous_tag="v2.0.0-rc.1",
            previous_tag_time=self.now - dt.timedelta(days=2),
            changed_files=["crates/arks-kinetic/src/lib.rs"],
            now_utc=self.now,
        )
        self.assertFalse(too_soon["ok"])

        docs_only = cadence.evaluate_release_cadence(
            tag="v2.0.0",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="scheduled",
            previous_tag="v2.0.0-rc.1",
            previous_tag_time=self.now - dt.timedelta(days=10),
            changed_files=["docs/release.md"],
            now_utc=self.now,
        )
        self.assertFalse(docs_only["ok"])

        ok_sched = cadence.evaluate_release_cadence(
            tag="v2.0.0",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="scheduled",
            previous_tag="v2.0.0-rc.1",
            previous_tag_time=self.now - dt.timedelta(days=8),
            changed_files=["crates/arks-kinetic/src/lib.rs"],
            now_utc=self.now,
        )
        self.assertTrue(ok_sched["ok"], msg=ok_sched["errors"])


if __name__ == "__main__":
    unittest.main()
