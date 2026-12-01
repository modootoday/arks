#!/usr/bin/env python3
"""Unit tests for v1.0 release notes extraction and release cadence gating.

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

## [1.3.6] - 2026-12-01

Feature-frozen 1.x GA maintenance patch resolving cross-worktree durable lease isolation.

### Fixed

- **Cross-Worktree Durable Lease Store (`crates/arks/src/cmd/lease.rs`):** open store under `repo.common_dir()`.

## [1.3.5] - 2026-12-01

Feature-frozen 1.x maintenance patch adding commit signature verification display.
"""

SAMPLE_CARGO_TOML = """[workspace]
members = ["crates/arks"]

[workspace.package]
version = "1.3.6"
rust-version = "1.88"
"""


class TestV1ReleaseNotesAndCadence(unittest.TestCase):
    def setUp(self) -> None:
        self.policy = cadence.load_release_policy()
        self.now = dt.datetime(2026, 12, 10, 12, 0, tzinfo=dt.timezone.utc)

    def test_extracts_live_v1_changelog_for_1_3_6(self) -> None:
        live_cl = (REPO_ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
        notes, meta = extractor.render_release_notes(live_cl, tag="v1.3.6")
        self.assertEqual(meta["tag"], "v1.3.6")
        self.assertEqual(meta["previous_tag"], "v1.3.5")
        self.assertIn("## arks v1.3.6 (2026-12-01)", notes)
        self.assertIn("Cross-Worktree Durable", notes)
        self.assertIn("compare/v1.3.5...v1.3.6", notes)
        self.assertFalse(extractor.is_boilerplate_release_notes(notes))

    def test_rejects_placeholder_and_hangul_sections(self) -> None:
        bad_todo = "# Changelog\n\n## [1.3.6] - 2026-12-01\n\n### Fixed\n- TODO fill in real changes before cutting tag.\n"
        with self.assertRaises(ValueError):
            extractor.render_release_notes(bad_todo, tag="v1.3.6")

        bad_hangul = (
            "# Changelog\n\n## [1.3.6] - 2026-12-01\n\n### Fixed\n"
            "- \ud55c\uae00 text must fail closed under english-only rule (minimum length padding).\n"
        )
        with self.assertRaises(ValueError):
            extractor.render_release_notes(bad_hangul, tag="v1.3.6")

    def test_scheduled_enforces_7_day_cooldown_and_product_changes(self) -> None:
        too_soon = cadence.evaluate_release_cadence(
            tag="v1.3.6",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="scheduled",
            previous_tag="v1.3.5",
            previous_tag_time=self.now - dt.timedelta(days=2),
            changed_files=["crates/arks/src/cmd/lease.rs"],
            now_utc=self.now,
        )
        self.assertFalse(too_soon["ok"])

        docs_only = cadence.evaluate_release_cadence(
            tag="v1.3.6",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="scheduled",
            previous_tag="v1.3.5",
            previous_tag_time=self.now - dt.timedelta(days=10),
            changed_files=["docs/release.md", "verify/scripts/run-v1-dogfood-routine.py"],
            now_utc=self.now,
        )
        self.assertFalse(docs_only["ok"])

        ok_sched = cadence.evaluate_release_cadence(
            tag="v1.3.6",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="scheduled",
            previous_tag="v1.3.5",
            previous_tag_time=self.now - dt.timedelta(days=8),
            changed_files=["crates/arks/src/cmd/lease.rs"],
            now_utc=self.now,
        )
        self.assertTrue(ok_sched["ok"], msg=ok_sched["errors"])

    def test_expedited_p0_passes_inside_cooldown(self) -> None:
        res = cadence.evaluate_release_cadence(
            tag="v1.3.6",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="expedited",
            expedited_class="p0-integrity-data-loss",
            expedited_reason="Resolves P0 cross-worktree durable lease isolation bypass (F-R14-002)",
            previous_tag="v1.3.5",
            previous_tag_time=self.now - dt.timedelta(hours=2),
            changed_files=["crates/arks/src/cmd/lease.rs"],
            now_utc=self.now,
        )
        self.assertTrue(res["ok"], msg=res["errors"])


if __name__ == "__main__":
    unittest.main()
