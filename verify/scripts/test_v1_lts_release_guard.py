#!/usr/bin/env python3
"""Unit tests for v1.0 LTS latest-channel protection guards.

Verifies that:
  - Stable higher-major tags (v2.0.0+) trigger superseded-LTS mode.
  - Prerelease tags (v2.0.0-rc.1) do NOT trigger superseded-LTS mode.
  - .github/workflows/release.yml wires outputs.is_superseded_lts into
    GitHub Releases (--latest=false), GHCR (latest=false), and npm (--tag v1-lts).

Run:
  python3 -m unittest verify/scripts/test_v1_lts_release_guard.py -v
"""

from __future__ import annotations

import pathlib
import re
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
HIGHER_MAJOR_GA_RE = re.compile(r"^v[2-9][0-9]*\.[0-9]+\.[0-9]+$")


class TestV1LtsReleaseGuard(unittest.TestCase):
    def test_higher_major_regex_matches_stable_v2_only(self) -> None:
        self.assertFalse(any(HIGHER_MAJOR_GA_RE.match(t) for t in ["v1.0.0", "v1.3.12"]))
        self.assertFalse(
            any(
                HIGHER_MAJOR_GA_RE.match(t)
                for t in ["v1.3.12", "v2.0.0-rc.1", "v2.0.0-alpha.1", "v2.0.0-beta.2"]
            )
        )
        self.assertTrue(any(HIGHER_MAJOR_GA_RE.match(t) for t in ["v1.3.12", "v2.0.0"]))
        self.assertTrue(any(HIGHER_MAJOR_GA_RE.match(t) for t in ["v1.3.12", "v2.1.3"]))

    def test_v1_release_workflow_and_npm_script_enforce_lts_guards(self) -> None:
        release_yml = (REPO_ROOT / ".github" / "workflows" / "release.yml").read_text(
            encoding="utf-8"
        )
        npm_script = (REPO_ROOT / "scripts" / "bootstrap-npm-publish.sh").read_text(
            encoding="utf-8"
        )
        self.assertIn("is_superseded_lts:", release_yml)
        self.assertIn("^v[2-9][0-9]*\\.[0-9]+\\.[0-9]+$", release_yml)
        self.assertIn("--latest=false", release_yml)
        self.assertIn("needs.github-release.outputs.is_superseded_lts == 'true'", release_yml)
        self.assertIn("--tag v1-lts", release_yml)
        self.assertIn("--tag) DIST_TAG=", npm_script)
        self.assertIn('PUBLISH_ARGS+=(--tag "$DIST_TAG")', npm_script)


if __name__ == "__main__":
    unittest.main()
