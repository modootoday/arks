#!/usr/bin/env python3
"""Unit tests for v2.0 release packaging, prerelease safety, and manifest rendering.

Run:
  python3 -m unittest verify/scripts/test_v2_release_packaging.py -v
"""

from __future__ import annotations

import importlib.util
import json
import pathlib
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]


def load_module(name: str, rel_path: str):
    path = REPO_ROOT / rel_path
    spec = importlib.util.spec_from_file_location(name, str(path))
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


manifest_mod = load_module("render_update_manifest", "packaging/update/render_manifest.py")
wheel_mod = load_module("build_wheels", "packaging/pypi/build_wheels.py")

SAMPLE_SHA = "a" * 64
SAMPLE_SUMS = "\n".join(
    f"{SAMPLE_SHA}  {fname}"
    for fname, _ in sorted(manifest_mod.TARGETS.values())
) + "\n"


class TestUpdateManifestRenderer(unittest.TestCase):
    def test_renders_all_eight_targets_and_min_glibc(self) -> None:
        checksums = manifest_mod.parse_checksums(SAMPLE_SUMS)
        doc = manifest_mod.render_manifest(tag="v2.0.0-rc.1", checksums=checksums)
        self.assertEqual(doc["version"], "2.0.0-rc.1")
        self.assertEqual(
            doc["sha256sums_url"],
            "https://github.com/modootoday/arks/releases/download/v2.0.0-rc.1/SHA256SUMS",
        )
        self.assertEqual(
            doc["attestation_url"],
            "https://github.com/modootoday/arks/releases/download/v2.0.0-rc.1/SHA256SUMS.dsse.json",
        )
        self.assertEqual(doc["min_glibc"], "2.39")
        self.assertEqual(len(doc["artifacts"]), 8)
        self.assertEqual(doc["artifacts"]["x86_64-pc-windows-msvc"]["format"], "zip")
        self.assertEqual(doc["artifacts"]["x86_64-unknown-linux-musl"]["format"], "tar.gz")

    def test_fails_closed_when_target_missing_or_hash_invalid(self) -> None:
        partial = "\n".join(SAMPLE_SUMS.splitlines()[:-1]) + "\n"
        with self.assertRaises(ValueError):
            manifest_mod.render_manifest(
                tag="v2.0.0",
                checksums=manifest_mod.parse_checksums(partial),
            )
        with self.assertRaises(ValueError):
            manifest_mod.parse_checksums("not-a-hex-hash  arks-x86_64-unknown-linux-gnu.tar.gz\n")

    def test_cli_writes_lf_json(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            sums = root / "SHA256SUMS"
            out = root / "manifest.json"
            sums.write_text(SAMPLE_SUMS, encoding="utf-8")
            rc = manifest_mod.main(["--tag", "v2.0.0", "--checksums", str(sums), "--out", str(out)])
            self.assertEqual(rc, 0)
            raw = out.read_bytes()
            self.assertNotIn(b"\r\n", raw)
            parsed = json.loads(raw.decode("utf-8"))
            self.assertEqual(parsed["version"], "2.0.0")
            self.assertEqual(len(parsed["artifacts"]), 8)


class TestPep440Normalization(unittest.TestCase):
    def test_normalizes_stable_and_semver_prereleases(self) -> None:
        self.assertEqual(wheel_mod.normalize_pep440_version("2.0.0"), "2.0.0")
        self.assertEqual(wheel_mod.normalize_pep440_version("v2.0.0"), "2.0.0")
        self.assertEqual(wheel_mod.normalize_pep440_version("2.0.0-rc.1"), "2.0.0rc1")
        self.assertEqual(wheel_mod.normalize_pep440_version("2.0.0-alpha.2"), "2.0.0a2")
        self.assertEqual(wheel_mod.normalize_pep440_version("2.0.0-beta.3"), "2.0.0b3")
        self.assertEqual(wheel_mod.normalize_pep440_version("2.0.0-dev.4"), "2.0.0.dev4")

    def test_rejects_unknown_prerelease_tag(self) -> None:
        with self.assertRaises(SystemExit):
            wheel_mod.normalize_pep440_version("2.0.0-weird.1")


class TestV2ReleaseWorkflowInvariants(unittest.TestCase):
    def test_release_workflow_and_npm_script_aligned_with_eight_targets(self) -> None:
        release_yml = (REPO_ROOT / ".github" / "workflows" / "release.yml").read_text(
            encoding="utf-8"
        )
        npm_script = (REPO_ROOT / "scripts" / "bootstrap-npm-publish.sh").read_text(
            encoding="utf-8"
        )
        # No stale v1 4-package linux name without libc suffix
        self.assertNotIn("arks-linux-x64 ", release_yml)
        self.assertNotIn("@modootoday/arks-linux-x64\"", npm_script)
        for pkg in (
            "arks-linux-x64-gnu",
            "arks-linux-x64-musl",
            "arks-linux-arm64-gnu",
            "arks-linux-arm64-musl",
            "arks-darwin-x64",
            "arks-darwin-arm64",
            "arks-win32-x64",
            "arks-win32-arm64",
        ):
            self.assertIn(pkg, release_yml)
            self.assertIn(pkg, npm_script)

        # RubyGems expects all 8 platform gems (including arm64-mingw-ucrt)
        self.assertIn('test "$GEM_COUNT" -eq 8', release_yml)
        self.assertNotIn('test "$GEM_COUNT" -eq 7', release_yml)

        # Self-update manifest rendered & attested
        self.assertIn("packaging/update/render_manifest.py", release_yml)
        self.assertIn("artifacts/manifest.json", release_yml)

        # Prerelease guards protect v1.x latest channels
        self.assertIn("--prerelease --latest=false", release_yml)
        self.assertIn("--tag next", release_yml)
        self.assertIn('DIST_TAG="next"', npm_script)


if __name__ == "__main__":
    unittest.main()
