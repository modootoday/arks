#!/usr/bin/env python3
"""Unit tests for release notes extraction, release cadence gating, main-ledger sync,
and release-ledger parity auditing.

Run:
  python3 -m unittest verify/scripts/test_release_governance.py -v
"""

from __future__ import annotations

import datetime as dt
import importlib.util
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


extractor = load_module("extract_release_notes", "scripts/extract-release-notes.py")
cadence = load_module("release_cadence_check", "scripts/release-cadence-check.py")
sync_main = load_module("sync_release_to_main", "scripts/sync-release-to-main.py")
parity = load_module("branch_parity_audit", "scripts/branch-parity-audit.py")

SAMPLE_CHANGELOG = """# Changelog

All notable changes to `arks` are documented in this file.

## [Unreleased]

- Pending batched fix in development.

## [1.3.5] - 2026-12-01

Feature-frozen 1.x maintenance release adding full commit signature verification display.

### Fixed

- **Commit Signature Output (`crates/arks/src/cmd/log_cmd.rs`):** implemented `--show-signature`
  and `log.showSignature` config parity across `arks log` and `arks show`.

## [1.3.4] - 2026-12-01

Feature-frozen 1.x maintenance release fixing partial-clone filters and sparse-checkout init.

### Fixed

- **Partial-Clone Filtering (`crates/arks-server`):** honored `uploadpack.allowFilter` across v1 and v2.
"""

SAMPLE_CARGO_TOML = """[workspace]
members = ["crates/arks"]

[workspace.package]
version = "1.3.5"
rust-version = "1.88"
"""


class TestExtractReleaseNotes(unittest.TestCase):
    def test_extracts_exact_section_with_supply_chain_and_compare_link(self) -> None:
        notes, meta = extractor.render_release_notes(SAMPLE_CHANGELOG, tag="v1.3.5")
        self.assertEqual(meta["tag"], "v1.3.5")
        self.assertEqual(meta["version"], "1.3.5")
        self.assertEqual(meta["date"], "2026-12-01")
        self.assertEqual(meta["previous_tag"], "v1.3.4")
        self.assertIn("## arks v1.3.5 (2026-12-01)", notes)
        self.assertIn("Commit Signature Output", notes)
        self.assertIn("### Supply Chain & Distribution", notes)
        self.assertIn("ghcr.io/modootoday/arks:1.3.5", notes)
        self.assertIn("compare/v1.3.4...v1.3.5", notes)
        self.assertNotIn("Partial-Clone Filtering", notes)
        self.assertFalse(extractor.is_boilerplate_release_notes(notes))

    def test_latest_skips_unreleased(self) -> None:
        notes, meta = extractor.render_release_notes(SAMPLE_CHANGELOG, latest=True)
        self.assertEqual(meta["tag"], "v1.3.5")
        self.assertIn("## arks v1.3.5", notes)

    def test_fails_closed_on_missing_empty_placeholder_or_hangul(self) -> None:
        with self.assertRaises(ValueError):
            extractor.render_release_notes(SAMPLE_CHANGELOG, tag="v1.3.9")

        empty_cl = "# Changelog\n\n## [1.3.5] - 2026-12-01\n\n## [1.3.4] - 2026-12-01\n"
        with self.assertRaises(ValueError):
            extractor.render_release_notes(empty_cl, tag="v1.3.5")

        todo_cl = "# Changelog\n\n## [1.3.5] - 2026-12-01\n\n### Fixed\n- TODO: describe this release properly later.\n"
        with self.assertRaises(ValueError):
            extractor.render_release_notes(todo_cl, tag="v1.3.5")

        hangul_cl = (
            "# Changelog\n\n## [1.3.5] - 2026-12-01\n\n### Fixed\n"
            "- \ud55c\uae00 text must fail closed under english-only rule (minimum length padding).\n"
        )
        with self.assertRaises(ValueError):
            extractor.render_release_notes(hangul_cl, tag="v1.3.5")

    def test_detects_legacy_boilerplate_stub(self) -> None:
        legacy = (
            "arks v1.3.5 — checksum-verified & attested GitHub Release assets "
            "(8 targets + CycloneDX 1.5 SBOM + Homebrew/Scoop/AUR recipes). "
            "External registry publishes are approve-gated OIDC jobs "
            "(environments: crates, npm, pypi, rubygems)."
        )
        self.assertTrue(extractor.is_boilerplate_release_notes(legacy))
        self.assertTrue(extractor.is_boilerplate_release_notes(""))


class TestReleaseCadenceCheck(unittest.TestCase):
    def setUp(self) -> None:
        self.policy = cadence.load_release_policy(REPO_ROOT / ".github" / "release-lines.json")
        self.now = dt.datetime(2026, 12, 10, 12, 0, tzinfo=dt.timezone.utc)

    def test_scheduled_passes_after_cooldown_with_product_changes(self) -> None:
        res = cadence.evaluate_release_cadence(
            tag="v1.3.5",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="scheduled",
            previous_tag="v1.3.4",
            previous_tag_time=self.now - dt.timedelta(days=8),
            changed_files=["crates/arks/src/cmd/log_cmd.rs", "CHANGELOG.md"],
            now_utc=self.now,
        )
        self.assertTrue(res["ok"], msg=res["errors"])
        self.assertEqual(res["product_change_count"], 1)

    def test_scheduled_blocks_before_7_day_cooldown(self) -> None:
        res = cadence.evaluate_release_cadence(
            tag="v1.3.5",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="scheduled",
            previous_tag="v1.3.4",
            previous_tag_time=self.now - dt.timedelta(hours=3),
            changed_files=["crates/arks/src/cmd/log_cmd.rs"],
            now_utc=self.now,
        )
        self.assertFalse(res["ok"])
        self.assertTrue(any("cooldown not satisfied" in e for e in res["errors"]))

    def test_scheduled_blocks_docs_or_harness_only_changes(self) -> None:
        res = cadence.evaluate_release_cadence(
            tag="v1.3.5",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="scheduled",
            previous_tag="v1.3.4",
            previous_tag_time=self.now - dt.timedelta(days=10),
            changed_files=["docs/release.md", "verify/scripts/run-v1-dogfood-routine.py"],
            now_utc=self.now,
        )
        self.assertFalse(res["ok"])
        self.assertTrue(any("no user-visible product changes" in e for e in res["errors"]))

    def test_expedited_requires_valid_class_and_reason(self) -> None:
        ok_res = cadence.evaluate_release_cadence(
            tag="v1.3.5",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="expedited",
            expedited_class="p0-integrity-data-loss",
            expedited_reason="Fixes P0 cross-worktree lease isolation bypass (F-R14-002)",
            previous_tag="v1.3.4",
            previous_tag_time=self.now - dt.timedelta(hours=2),
            changed_files=["crates/arks/src/cmd/lease.rs"],
            now_utc=self.now,
        )
        self.assertTrue(ok_res["ok"], msg=ok_res["errors"])

        bad_res = cadence.evaluate_release_cadence(
            tag="v1.3.5",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="expedited",
            expedited_class="routine-refactor",
            expedited_reason="",
            previous_tag="v1.3.4",
            previous_tag_time=self.now - dt.timedelta(hours=2),
            changed_files=["crates/arks/src/cmd/lease.rs"],
            now_utc=self.now,
        )
        self.assertFalse(bad_res["ok"])
        self.assertGreaterEqual(len(bad_res["errors"]), 2)

    def test_owner_override_requires_reason_and_waives_cooldown(self) -> None:
        res = cadence.evaluate_release_cadence(
            tag="v1.3.5",
            cargo_toml_text=SAMPLE_CARGO_TOML,
            changelog_text=SAMPLE_CHANGELOG,
            policy=self.policy,
            release_class="owner-override",
            expedited_reason="Owner explicitly authorized immediate patch release",
            previous_tag="v1.3.4",
            previous_tag_time=self.now - dt.timedelta(hours=1),
            changed_files=["docs/release.md"],
            now_utc=self.now,
        )
        self.assertTrue(res["ok"], msg=res["errors"])
        self.assertTrue(res["warnings"])


class TestSyncReleaseToMain(unittest.TestCase):
    def test_merge_changelog_orders_descending_and_is_idempotent(self) -> None:
        base = """# Changelog

## [Unreleased]

- Control-plane work.

## [1.3.0] - 2026-11-29

Initial 1.3.0 release with scale benchmarks and stress hardening.
"""
        incoming = {
            "1.3.1": "## [1.3.1] - 2026-11-30\n\nSecurity and atomicity maintenance patch across core crates.",
            "1.3.2": "## [1.3.2] - 2026-12-01\n\nCycle 1 dogfooding maintenance release with CLI and hub fixes.",
        }
        merged, ins, upd = sync_main.merge_changelog_sections(base, incoming)
        self.assertEqual(ins, ["1.3.1", "1.3.2"])
        self.assertEqual(upd, [])
        self.assertLess(merged.index("## [Unreleased]"), merged.index("## [1.3.2]"))
        self.assertLess(merged.index("## [1.3.2]"), merged.index("## [1.3.1]"))
        self.assertLess(merged.index("## [1.3.1]"), merged.index("## [1.3.0]"))
        self.assertIn("- Control-plane work.", merged)

        # Second pass must be a strict no-op
        merged2, ins2, upd2 = sync_main.merge_changelog_sections(merged, incoming)
        self.assertEqual(merged2, merged)
        self.assertEqual(ins2, [])
        self.assertEqual(upd2, [])

    def test_apply_sync_updates_all_public_surface_files_idempotently(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs").mkdir(parents=True)
            (root / "CHANGELOG.md").write_text(
                "# Changelog\n\n## [Unreleased]\n\n## [1.3.0] - 2026-11-29\n\nInitial 1.3.0 release notes with sufficient length.\n",
                encoding="utf-8",
            )
            (root / "SECURITY.md").write_text(
                "| `1.x` (current `v1.3.0`, starting at `v1.0.0`) | `v1.0` | Active |\n",
                encoding="utf-8",
            )
            (root / "docs" / "index.md").write_text(
                '---\nschema:\n  softwareVersion: "1.3.1"\n---\n',
                encoding="utf-8",
            )
            (root / "docs" / "release.md").write_text(
                "\n".join(
                    [
                        "| Workspace | **`1.3.0`** on `main` (latest live tag [`v1.3.1`](https://github.com/modootoday/arks/releases/tag/v1.3.1)) |",
                        "| Git tag | Push tag (for example `v1.3.2`) |",
                        "| `1.x` | (`v1.0.0`–`v1.3.1`, planned EOL `2027-11-30`) |",
                        "| **GitHub Releases** | `gh` | Verified | **Live ([`v1.3.1`](https://github.com/modootoday/arks/releases/tag/v1.3.1) — 22 assets published)** |",
                        "| **Homebrew Tap** | `hb` | Verified | **Live (`1.3.0`)** (`brew install`) |",
                        "| **Scoop Bucket** | `sc` | Verified | **Live (`1.3.0`)** (`scoop install`) |",
                        "| **GHCR Container** | `ghcr` | Verified | **Live (`v1.3.0`)** (`ghcr.io`) |",
                        "| `crates` | `pub` | Verified | **OIDC live (`1.3.0`)** |",
                        "| `pypi` | `pub` | Verified | **OIDC live (`1.3.0`, 8 wheels)** |",
                        "| `npm` | `pub` | Verified | **OIDC live (`1.3.0`)** |",
                        "| `rubygems` | `pub` | Verified | **OIDC live (`1.3.0`, 7 platform gems)** |",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            incoming = {
                "1.3.5": "## [1.3.5] - 2026-12-01\n\nFeature-frozen 1.x patch release with signature verification output."
            }
            check_res = sync_main.apply_sync(
                repo_root=root, incoming_sections=incoming, live_version="1.3.5", check_only=True
            )
            self.assertTrue(check_res["changed"])
            self.assertEqual(
                set(check_res["changed_files"]),
                {"CHANGELOG.md", "SECURITY.md", "docs/index.md", "docs/release.md"},
            )
            # Check mode did not write
            self.assertNotIn("1.3.5", (root / "CHANGELOG.md").read_text(encoding="utf-8"))

            res = sync_main.apply_sync(
                repo_root=root, incoming_sections=incoming, live_version="1.3.5", check_only=False
            )
            self.assertTrue(res["changed"])
            self.assertIn("current `v1.3.5`", (root / "SECURITY.md").read_text(encoding="utf-8"))
            self.assertIn('softwareVersion: "1.3.5"', (root / "docs" / "index.md").read_text(encoding="utf-8"))
            rel_txt = (root / "docs" / "release.md").read_text(encoding="utf-8")
            self.assertIn("latest live tag [`v1.3.5`]", rel_txt)
            self.assertIn("(for example `v1.3.6`)", rel_txt)
            self.assertIn("(`v1.0.0`–`v1.3.5`, planned EOL", rel_txt)
            self.assertIn("**Live (`1.3.5`)**", rel_txt)
            self.assertIn("**Live (`v1.3.5`)**", rel_txt)
            self.assertIn("**OIDC live (`1.3.5`, 8 wheels)**", rel_txt)
            self.assertIn("**OIDC live (`1.3.5`, 7 platform gems)**", rel_txt)

            # Second sync is a no-op
            res2 = sync_main.apply_sync(
                repo_root=root, incoming_sections=incoming, live_version="1.3.5", check_only=False
            )
            self.assertFalse(res2["changed"])

    def test_dual_line_v2_ga_promotion_and_subsequent_v1_lts_patch_coexist(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs").mkdir(parents=True)
            (root / "CHANGELOG.md").write_text(
                "# Changelog\n\n## [Unreleased]\n\n## [1.3.11] - 2026-12-03\n\nStable 1.x LTS baseline release.\n",
                encoding="utf-8",
            )
            (root / "SECURITY.md").write_text(
                "\n".join(
                    [
                        "| `1.x` (current `v1.3.11`, starting at `v1.0.0`) | `v1.0` | Active GA Maintenance (Feature-Frozen) |",
                        "| `2.x` (pre-GA) | `v2.0` | Active Next-Major Development |",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            (root / "docs" / "index.md").write_text(
                '---\nschema:\n  softwareVersion: "1.3.11"\n---\n',
                encoding="utf-8",
            )
            (root / "docs" / "release.md").write_text(
                "\n".join(
                    [
                        "| Workspace | **`1.3.0`** on `main` (latest live tag [`v1.3.11`](https://github.com/modootoday/arks/releases/tag/v1.3.11)) |",
                        "| Git tag | Push tag (for example `v1.3.12`) |",
                        "| **`1.x` GA LTS** | `v1.0` | Maintenance (feature-frozen) | Security fixes (`v1.0.0`–`v1.3.11`, planned EOL `2027-11-30`) |",
                        "| **`2.x` next-major** | `v2.0` | Active development (pre-GA) | Next-major features; promoted to primary GA on `v2.0.0` |",
                        "| **GitHub Releases** | `gh` | Verified | **Live ([`v1.3.11`](https://github.com/modootoday/arks/releases/tag/v1.3.11) — 22 assets published)** |",
                        "| **Homebrew Tap** | `hb` | Verified | **Live (`1.3.11`)** (`brew install`) |",
                        "| **Scoop Bucket** | `sc` | Verified | **Live (`1.3.11`)** (`scoop install`) |",
                        "| **GHCR Container** | `ghcr` | Verified | **Live (`v1.3.11`)** (`ghcr.io`) |",
                        "| `crates` | `pub` | Verified | **OIDC live (`1.3.11`)** |",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )

            # 1. Prerelease v2.0.0-rc.1 MUST be rejected by GA main ledger sync
            with self.assertRaises(ValueError):
                sync_main.apply_sync(
                    repo_root=root,
                    incoming_sections={
                        "2.0.0-rc.1": "## [2.0.0-rc.1] - 2026-12-04\n\nPrerelease candidate."
                    },
                    live_version="2.0.0-rc.1",
                    check_only=False,
                )

            # 2. v2.0.0 GA promotes 2.x while preserving 1.x GA LTS row verbatim at v1.3.11
            res_v2 = sync_main.apply_sync(
                repo_root=root,
                incoming_sections={
                    "2.0.0": "## [2.0.0] - 2026-12-10\n\nKinetic dual-plane GA release with full 1.x interoperability."
                },
                live_version="2.0.0",
                check_only=False,
            )
            self.assertEqual(res_v2["live_version"], "2.0.0")
            self.assertEqual(res_v2["v1_version"], "1.3.11")
            self.assertEqual(res_v2["v2_version"], "2.0.0")
            sec_txt = (root / "SECURITY.md").read_text(encoding="utf-8")
            self.assertIn("`1.x` (current `v1.3.11`, starting at `v1.0.0`)", sec_txt)
            self.assertIn("`2.x` (current `v2.0.0`, starting at `v2.0.0`)", sec_txt)
            rel_txt = (root / "docs" / "release.md").read_text(encoding="utf-8")
            self.assertIn("latest live tag [`v2.0.0`]", rel_txt)
            self.assertIn("(`v1.0.0`–`v1.3.11`, planned EOL", rel_txt)
            self.assertIn("`v2.0.0`–`v2.0.0`", rel_txt)
            self.assertIn('softwareVersion: "2.0.0"', (root / "docs" / "index.md").read_text(encoding="utf-8"))

            # 3. Subsequent v1.3.12 LTS patch updates 1.x rows WITHOUT downgrading overall live from 2.0.0
            res_v1_patch = sync_main.apply_sync(
                repo_root=root,
                incoming_sections={
                    "1.3.12": "## [1.3.12] - 2026-12-15\n\nMaintenance security patch on feature-frozen v1.0 LTS."
                },
                live_version="1.3.12",
                check_only=False,
            )
            self.assertEqual(res_v1_patch["live_version"], "2.0.0")
            self.assertEqual(res_v1_patch["v1_version"], "1.3.12")
            self.assertEqual(res_v1_patch["v2_version"], "2.0.0")
            sec_after = (root / "SECURITY.md").read_text(encoding="utf-8")
            self.assertIn("`1.x` (current `v1.3.12`, starting at `v1.0.0`)", sec_after)
            self.assertIn("`2.x` (current `v2.0.0`, starting at `v2.0.0`)", sec_after)
            rel_after = (root / "docs" / "release.md").read_text(encoding="utf-8")
            self.assertIn("(`v1.0.0`–`v1.3.12`, planned EOL", rel_after)
            self.assertIn("latest live tag [`v2.0.0`]", rel_after)
            self.assertIn("**Live (`2.0.0`)**", rel_after)
            self.assertIn('softwareVersion: "2.0.0"', (root / "docs" / "index.md").read_text(encoding="utf-8"))

    def test_release_sync_workflows_skip_prereleases_and_fetch_v2(self) -> None:
        main_sync = (REPO_ROOT / ".github" / "workflows" / "release-main-sync.yml").read_text(
            encoding="utf-8"
        )
        docs_sync = (REPO_ROOT / ".github" / "workflows" / "release-docs-sync.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn("github.event.workflow_run.event == 'push'", main_sync)
        self.assertIn("!contains(github.event.workflow_run.head_branch, '-')", main_sync)
        self.assertIn("for br in v1.0 v2.0", main_sync)
        self.assertIn("github.event.release.prerelease != true", docs_sync)
        self.assertIn("!contains(github.event.release.tag_name, '-')", docs_sync)


class TestBranchParityReleaseLedger(unittest.TestCase):
    def test_detects_missing_changelog_and_boilerplate_release_notes(self) -> None:
        releases = [
            {
                "tag_name": "v1.3.5",
                "draft": False,
                "prerelease": False,
                "body": (
                    "arks v1.3.5 — checksum-verified & attested GitHub Release assets "
                    "(8 targets + CycloneDX 1.5 SBOM + Homebrew/Scoop/AUR recipes)."
                ),
            },
            {
                "tag_name": "v1.3.4",
                "draft": False,
                "prerelease": False,
                "body": "## arks v1.3.4\n\n### Fixed\n- Real change details.\n\n### Supply Chain\n- Verified.\n",
            },
            {
                "tag_name": "v1.3.3",
                "draft": False,
                "prerelease": False,
                "body": "## arks v1.3.3\n\n### Fixed\n- Real change details.\n",
            },
            {
                "tag_name": "v1.3.6",
                "draft": True,
                "prerelease": False,
                "body": "",
            },
            {
                "tag_name": "v0.4.0",
                "draft": False,
                "prerelease": False,
                "body": "",
            },
        ]
        res = parity.analyze_release_ledger_parity(
            main_changelog_text=SAMPLE_CHANGELOG,
            releases=releases,
        )
        self.assertEqual(res["checked_releases"], 3)
        self.assertEqual(res["missing_in_main_changelog"], ["v1.3.3"])
        self.assertEqual(res["boilerplate_release_notes"], ["v1.3.5"])


class TestOciSigningWorkflows(unittest.TestCase):
    def test_release_and_oci_sign_workflows_sign_immutable_digests(self) -> None:
        release_yml = (REPO_ROOT / ".github" / "workflows" / "release.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn("sigstore/cosign-installer@v4.1.4", release_yml)
        self.assertNotIn("sigstore/cosign-installer@v4\n", release_yml)
        self.assertIn(
            "ghcr.io/modootoday/arks@${{ steps.push.outputs.digest }}",
            release_yml,
        )
        self.assertIn('cosign sign --yes "$IMAGE_REF"', release_yml)

        oci_sign_yml = (REPO_ROOT / ".github" / "workflows" / "oci-sign.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn("workflow_dispatch:", oci_sign_yml)
        self.assertNotIn("pull_request_target", oci_sign_yml)
        self.assertIn("sigstore/cosign-installer@v4.1.4", oci_sign_yml)
        self.assertIn("docker/login-action@v4", oci_sign_yml)
        self.assertIn("${INPUT_TAG#v}", oci_sign_yml)
        self.assertIn("docker buildx imagetools inspect", oci_sign_yml)
        self.assertIn("^sha256:[0-9a-f]{64}$", oci_sign_yml)
        self.assertIn('cosign sign --yes "ghcr.io/${GITHUB_REPOSITORY}@${DIGEST}"', oci_sign_yml)
        self.assertNotIn("format('ghcr.io/{0}:{1}'", oci_sign_yml)


if __name__ == "__main__":
    unittest.main()
