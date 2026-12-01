#!/usr/bin/env python3
"""Unit tests for the two-layer release-driven public-surface sync pipeline.

Covers:
  - scripts/release-docs-sync.py Layer 1 receipt parser, CSV matrix parser,
    live-tag vs example-tag detection, drift detection, idle 0-cost skip,
    in-flight/cap guards, and main-only PR target invariant.
  - scripts/release-docs-sync.py Layer 2 Egress Proxy network.allowlist payload,
    gemini-4-neon default, fail-closed rejection of deprecated gemini-4-carbon,
    raw+base64 secret masking, read-only smoke prompt, and Level A1 default.
  - .github/workflows/release-docs-sync.yml YAML syntax and schema invariants.

Run:
  python3 -m unittest verify/scripts/test_release_docs_sync.py -v
"""

from __future__ import annotations

import importlib.util
import json
import pathlib
import shutil
import subprocess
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


sync_mod = load_module("release_docs_sync", "scripts/release-docs-sync.py")
invoker_mod = load_module("invoke_antigravity_agent", "scripts/invoke-antigravity-agent.py")
agy_gov = load_module("agy_governance_check", "verify/scripts/agy-governance-check.py")


class TestReceiptAndMatrixParsers(unittest.TestCase):
    def test_parse_docker_cleanroom_receipt_and_nested_subreceipt(self) -> None:
        raw = json.dumps(
            {
                "gate": "v1-3-1-cleanroom",
                "timestamp_utc": "2026-12-01T00:00:00Z",
                "in_docker": True,
                "stock_git": "git version 2.39.5",
                "cli_survey": {"total_commands": 185, "verified": 185, "partial": 0},
                "overall": "PASS",
            }
        ).encode("utf-8")
        rec = sync_mod.parse_receipt_blob(
            ".spec/evidence/20261201000000-v1-3-1-cleanroom/results/sub1/receipt.json",
            raw,
            present_on_main=True,
        )
        self.assertTrue(rec["valid_json"])
        self.assertTrue(rec["is_docker_cleanroom"])
        self.assertEqual(rec["evidence_id"], "20261201000000-v1-3-1-cleanroom")
        self.assertEqual(rec["timestamp_prefix"], "20261201000000")
        self.assertEqual(rec["cli_survey"]["verified"], 185)
        self.assertEqual(rec["overall"], "PASS")
        self.assertEqual(len(rec["sha256"]), 64)

    def test_parse_host_advisory_and_invalid_json_fail_honestly(self) -> None:
        host_raw = json.dumps(
            {
                "gate": "host-advisory-smoke",
                "in_docker": False,
                "venue": "host-advisory",
                "overall": "PASS",
            }
        ).encode("utf-8")
        host_rec = sync_mod.parse_receipt_blob(
            ".spec/evidence/20261201010000-host-advisory/receipt.json",
            host_raw,
        )
        self.assertTrue(host_rec["valid_json"])
        self.assertFalse(host_rec["is_docker_cleanroom"])

        bad_rec = sync_mod.parse_receipt_blob(
            ".spec/evidence/20261201020000-corrupt/receipt.json",
            b"{not-valid-json",
        )
        self.assertFalse(bad_rec["valid_json"])
        self.assertFalse(bad_rec["is_docker_cleanroom"])
        self.assertIn("parse_error", bad_rec)

    def test_parse_real_repo_matrices(self) -> None:
        cli_path = REPO_ROOT / "verify/matrices/cli-git-help-matrix.csv"
        cli = sync_mod.parse_matrix_csv_blob(
            "verify/matrices/cli-git-help-matrix.csv",
            cli_path.read_text(encoding="utf-8"),
        )
        self.assertEqual(cli["kind"], "cli_survey")
        self.assertEqual(cli["must_implement_total"], 185)
        self.assertEqual(cli["must_implement_status_counts"].get("Verified"), 185)

        daemon_path = REPO_ROOT / "verify/matrices/daemon-git-arks-e2e-matrix.csv"
        daemon = sync_mod.parse_matrix_csv_blob(
            "verify/matrices/daemon-git-arks-e2e-matrix.csv",
            daemon_path.read_text(encoding="utf-8"),
        )
        self.assertEqual(daemon["kind"], "daemon_matrix")
        self.assertEqual(daemon["status_counts"].get("Parity"), 37)

        hub_path = REPO_ROOT / "verify/matrices/hub-gh-arks-e2e-matrix.csv"
        hub = sync_mod.parse_matrix_csv_blob(
            "verify/matrices/hub-gh-arks-e2e-matrix.csv",
            hub_path.read_text(encoding="utf-8"),
        )
        self.assertEqual(hub["kind"], "hub_matrix")
        self.assertEqual(hub["v1_total"], 171)
        self.assertEqual(hub["v1_status_counts"].get("Verified"), 171)


class TestSyncDecisionAndIdleSkip(unittest.TestCase):
    def _base_main_surface(self) -> dict:
        return {
            "referenced_evidence_ids": ["20261129201620-v1-2-0-scale-bench-final"],
            "latest_referenced_timestamp": "20261129201620",
            "release_md_tags": ["v1.3.0"],
            "completion_md_excerpt_has": {
                "raw_text": "185/185 commands Verified, 37/37 options Parity, 171/171 v1 commands verified"
            },
            "charts": [],
        }

    def test_idle_zero_cost_skip_when_aligned(self) -> None:
        needs, reasons, why = sync_mod.evaluate_sync_needs(
            release_tag="v1.3.0",
            release_is_draft=False,
            explicit_tag=False,
            workspace_version="1.3.0",
            receipts=[
                {
                    "path": ".spec/evidence/20261129201620-v1-2-0-scale-bench-final/receipt.json",
                    "evidence_id": "20261129201620-v1-2-0-scale-bench-final",
                    "timestamp_prefix": "20261129201620",
                    "valid_json": True,
                    "is_docker_cleanroom": True,
                    "present_on_main": True,
                }
            ],
            csv_matrices=[
                {
                    "path": "verify/matrices/cli-git-help-matrix.csv",
                    "kind": "cli_survey",
                    "total_rows": 195,
                    "must_implement_total": 185,
                    "must_implement_status_counts": {"Verified": 185},
                }
            ],
            drift_errors=[],
            drift_warnings=[],
            main_surface=self._base_main_surface(),
            open_prs=[],
        )
        self.assertFalse(needs)
        self.assertEqual(reasons, [])
        self.assertEqual(why, "public_surface_up_to_date")

    def test_detects_drift_new_tag_and_new_cleanroom_receipt_only(self) -> None:
        needs, reasons, why = sync_mod.evaluate_sync_needs(
            release_tag="v1.3.1",
            release_is_draft=False,
            explicit_tag=True,
            workspace_version="1.3.1",
            receipts=[
                {
                    "path": ".spec/evidence/20261201010000-v1-3-1-cleanroom/receipt.json",
                    "evidence_id": "20261201010000-v1-3-1-cleanroom",
                    "timestamp_prefix": "20261201010000",
                    "valid_json": True,
                    "is_docker_cleanroom": True,
                    "present_on_main": True,
                    "gate": "v1-3-1-cleanroom",
                    "overall": "PASS",
                },
                {
                    # Host-advisory receipt MUST NOT trigger verified clean-room sync
                    "path": ".spec/evidence/20261201020000-host-advisory/receipt.json",
                    "evidence_id": "20261201020000-host-advisory",
                    "timestamp_prefix": "20261201020000",
                    "valid_json": True,
                    "is_docker_cleanroom": False,
                    "present_on_main": True,
                },
            ],
            csv_matrices=[],
            drift_errors=["Broken link in README.md"],
            drift_warnings=[],
            main_surface=self._base_main_surface(),
            open_prs=[],
        )
        self.assertTrue(needs)
        self.assertEqual(why, "sync_required")
        codes = [r["code"] for r in reasons]
        self.assertIn("public_surface_drift", codes)
        self.assertIn("release_tag_not_in_docs", codes)
        self.assertIn("new_cleanroom_receipts", codes)
        new_rec_reason = next(r for r in reasons if r["code"] == "new_cleanroom_receipts")
        self.assertEqual(new_rec_reason["count"], 1)

    def test_skips_when_docs_lane_locked_or_pr_cap_reached(self) -> None:
        needs_locked, _, why_locked = sync_mod.evaluate_sync_needs(
            release_tag="v1.3.1",
            release_is_draft=False,
            explicit_tag=True,
            workspace_version="1.3.1",
            receipts=[],
            csv_matrices=[],
            drift_errors=[],
            drift_warnings=[],
            main_surface=self._base_main_surface(),
            open_prs=[
                {
                    "number": 401,
                    "baseRefName": "main",
                    "headRefName": "agy/docs/some-other-docs-pr",
                    "body": "- **Lane:** L-docs",
                }
            ],
        )
        self.assertFalse(needs_locked)
        self.assertEqual(why_locked, "in_flight_docs_pr_or_lane_locked")

        capped_prs = [
            {
                "number": 500 + i,
                "baseRefName": "main",
                "headRefName": f"agy/fix/other-{i}",
                "body": "- **Lane:** L-security",
            }
            for i in range(3)
        ]
        needs_cap, _, why_cap = sync_mod.evaluate_sync_needs(
            release_tag="v1.3.1",
            release_is_draft=False,
            explicit_tag=True,
            workspace_version="1.3.1",
            receipts=[],
            csv_matrices=[],
            drift_errors=[],
            drift_warnings=[],
            main_surface=self._base_main_surface(),
            open_prs=capped_prs,
            max_per_base=3,
            max_total=6,
        )
        self.assertFalse(needs_cap)
        self.assertEqual(why_cap, "agent_pr_cap_reached")

    def test_live_tag_regex_ignores_example_tags_in_release_md(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs").mkdir(parents=True, exist_ok=True)
            (root / "docs" / "release.md").write_text(
                "\n".join(
                    [
                        "| Workspace / crate `version` | **`1.3.0`** on `main` (latest live tag [`v1.3.0`](https://github.com/modootoday/arks/releases/tag/v1.3.0)) |",
                        "| Git tag | Push an annotated tag matching `v*` (for example `v1.3.1`) when cutting a public release |",
                        "| **`2.x` next-major** | Promoted to primary GA on `v2.0.0` |",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            ms = sync_mod.inspect_main_public_surface(root)
        self.assertIn("v1.3.0", ms["release_md_tags"])
        # Example tag "(for example v1.3.1)" and future v2.0.0 must NOT be treated as live
        self.assertNotIn("v1.3.1", ms["release_md_tags"])
        self.assertNotIn("v2.0.0", ms["release_md_tags"])

    def test_sanitize_branch_matches_agy_taxonomy_and_target_always_main(self) -> None:
        for tag in ("v1.3.1", "v2.0.0-rc.1", "v10.20.30+build.very.long.metadata.suffix.extra"):
            br = sync_mod.sanitize_tag_for_branch(tag)
            self.assertRegex(br, agy_gov.BRANCH_RE)
        self.assertEqual(sync_mod.TARGET_BASE_BRANCH, "main")

    def test_cmd_invoke_skips_with_zero_api_calls_when_idle(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bundle_path = pathlib.Path(tmp) / "receipt-bundle.json"
            bundle_path.write_text(
                json.dumps(
                    {
                        "repo": "modootoday/arks",
                        "target_base_branch": "main",
                        "needs_agent": False,
                        "release": {"tag": "v1.3.0", "source_ref": "v1.3.0"},
                    }
                ),
                encoding="utf-8",
            )
            ns = type(
                "Args",
                (),
                {
                    "bundle_json": str(bundle_path),
                    "repo": None,
                    "model": "gemini-4-neon",
                    "agent": sync_mod.DEFAULT_AGENT,
                    "force_smoke": False,
                    "dry_run": False,
                    "auto_merge": False,
                    "poll_interval": 1,
                    "timeout_seconds": 10,
                    "out_json": None,
                },
            )()
            rc = sync_mod.cmd_invoke(ns)
            self.assertEqual(rc, 0)


class TestLayer2PayloadSecurityAndWorkflow(unittest.TestCase):
    def test_model_validation_defaults_to_neon_and_rejects_deprecated_carbon(self) -> None:
        self.assertEqual(sync_mod.DEFAULT_MODEL, "gemini-4-neon")
        self.assertEqual(sync_mod.validate_model(""), "gemini-4-neon")
        for m in ("gemini-4-neon", "gemini-4-argon", "gemini-4-hydrogen"):
            self.assertEqual(sync_mod.validate_model(m), m)
        with self.assertRaises(ValueError):
            sync_mod.validate_model("gemini-4-carbon")
        with self.assertRaises(ValueError):
            sync_mod.validate_model("unknown-model")

    def test_egress_proxy_allowlist_and_secret_masking(self) -> None:
        fake_pat = "github_pat_release_docs_sync_secret_98765"
        payload = sync_mod.build_interaction_payload(
            prompt="Run docs sync",
            repo="modootoday/arks",
            model="gemini-4-neon",
            github_pat=fake_pat,
        )
        self.assertEqual(payload["agent"], "antigravity-preview-09-2026")
        self.assertEqual(payload["agent_config"], {"type": "antigravity", "model": "gemini-4-neon"})
        self.assertTrue(payload["background"])

        env_cfg = payload["environment"]
        self.assertEqual(env_cfg["type"], "remote")
        self.assertNotIn("env", env_cfg)
        self.assertEqual(env_cfg["sources"][0]["source"], "https://github.com/modootoday/arks")
        self.assertEqual(env_cfg["sources"][0]["target"], "/workspace/arks")

        by_domain = {r["domain"]: r for r in env_cfg["network"]["allowlist"]}
        self.assertEqual(
            set(by_domain.keys()),
            {"api.github.com", "github.com", "raw.githubusercontent.com", "objects.githubusercontent.com"},
        )
        self.assertEqual(by_domain["api.github.com"]["transform"]["Authorization"], f"Bearer {fake_pat}")
        expected_basic = invoker_mod.encode_git_basic_token(fake_pat)
        self.assertEqual(by_domain["github.com"]["transform"]["Authorization"], f"Basic {expected_basic}")
        self.assertNotIn("transform", by_domain["raw.githubusercontent.com"])

        redacted = invoker_mod.redact_secrets(json.dumps(payload), [fake_pat])
        self.assertNotIn(fake_pat, redacted)
        self.assertNotIn(expected_basic, redacted)

    def test_prompts_enforce_read_only_smoke_and_level_a1_default(self) -> None:
        sample_bundle = {
            "target_base_branch": "main",
            "sync_branch": "agy/docs/release-sync-v1-3-1",
            "needs_agent": True,
            "decision_reason": "sync_required",
            "release": {"tag": "v1.3.1", "source_ref": "v1.3.1", "workspace_version": "1.3.1"},
            "sync_reasons": [{"code": "release_tag_not_in_docs", "detail": "missing v1.3.1"}],
            "drift_audit": {"errors": [], "warnings": []},
            "matrices": {"csv": []},
            "receipts": [],
            "main_surface": {},
            "receipt_count": 0,
            "cleanroom_receipt_count": 0,
        }
        smoke_prompt = sync_mod.build_docs_sync_prompt(
            sample_bundle,
            repo="modootoday/arks",
            force_smoke=True,
            auto_merge=True,
        )
        self.assertIn("READ-ONLY smoke test", smoke_prompt)
        self.assertIn("Do NOT modify files", smoke_prompt)
        self.assertNotIn("enablePullRequestAutoMerge", smoke_prompt)

        a1_prompt = sync_mod.build_docs_sync_prompt(
            sample_bundle,
            repo="modootoday/arks",
            force_smoke=False,
            auto_merge=False,
        )
        self.assertIn("Default Level A1 (`needs-human`) policy", a1_prompt)
        self.assertIn("STOP without enabling auto-merge", a1_prompt)
        self.assertIn("--base main", a1_prompt)
        self.assertIn("public-surface-drift-check.py --strict", a1_prompt)
        self.assertIn("agy-governance-check.py gate --base origin/main", a1_prompt)

        auto_prompt = sync_mod.build_docs_sync_prompt(
            sample_bundle,
            repo="modootoday/arks",
            force_smoke=False,
            auto_merge=True,
        )
        self.assertIn("enablePullRequestAutoMerge", auto_prompt)

    def test_workflow_yaml_parses_and_enforces_contracts(self) -> None:
        wf_path = REPO_ROOT / ".github" / "workflows" / "release-docs-sync.yml"
        wf_text = wf_path.read_text(encoding="utf-8")
        self.assertNotIn("gemini-4-carbon", wf_text)
        self.assertIn("gemini-4-neon", wf_text)
        self.assertIn("GEMINI_API_KEY", wf_text)
        self.assertIn("ARKS_PORT_BOT_TOKEN", wf_text)
        self.assertIn("types: [published]", wf_text)

        # Parse with PyYAML if available, else Ruby stdlib YAML if available
        parsed = None
        try:
            import yaml  # type: ignore

            parsed = yaml.safe_load(wf_text)
        except ImportError:
            ruby = shutil.which("ruby")
            if ruby:
                proc = subprocess.run(
                    [ruby, "-ryaml", "-rjson", "-e", "puts JSON.generate(YAML.load_file(ARGV[0]))", str(wf_path)],
                    text=True,
                    capture_output=True,
                    check=True,
                )
                parsed = json.loads(proc.stdout)

        if parsed is not None:
            self.assertEqual(parsed["name"], "Release Docs Sync")
            self.assertIn("extract", parsed["jobs"])
            self.assertIn("sync", parsed["jobs"])
            on_block = parsed.get("on") or parsed.get(True) or parsed.get("true") or {}
            inputs = on_block["workflow_dispatch"]["inputs"]
            for key in ("release_tag", "source_ref", "force_smoke", "dry_run", "auto_merge", "model"):
                self.assertIn(key, inputs)
            self.assertEqual(inputs["model"]["default"], "gemini-4-neon")
            self.assertEqual(inputs["model"]["options"], ["gemini-4-neon", "gemini-4-argon", "gemini-4-hydrogen"])
            self.assertIs(inputs["auto_merge"]["default"], True)


if __name__ == "__main__":
    unittest.main()
