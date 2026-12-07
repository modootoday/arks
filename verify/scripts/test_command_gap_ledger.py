#!/usr/bin/env python3
"""Unit tests for verify/scripts/command-gap-ledger.py."""

from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent / "command-gap-ledger.py"
SPEC = importlib.util.spec_from_file_location("command_gap_ledger", SCRIPT_PATH)
assert SPEC and SPEC.loader
cgl = importlib.util.module_from_spec(SPEC)
sys.modules["command_gap_ledger"] = cgl
SPEC.loader.exec_module(cgl)


class CommandGapLedgerTests(unittest.TestCase):
    def test_scrub_redacts_secrets_paths_urls_emails_and_hangul(self) -> None:
        raw = (
            "arks api --header 'Authorization: Bearer secretTok123' "
            "ghp_1234567890abcdef https://private.example.com/x "
            "user@example.com C:\\Users\\alice\\repo\\secret.txt \ud55c\uae00"
        )
        scrubbed = cgl.scrub_text(raw)
        self.assertNotIn("secretTok123", scrubbed)
        self.assertNotIn("ghp_1234567890abcdef", scrubbed)
        self.assertNotIn("https://", scrubbed)
        self.assertNotIn("user@example.com", scrubbed)
        self.assertNotIn("alice", scrubbed)
        self.assertIsNone(cgl.HANGUL_RE.search(scrubbed))

    def test_record_and_classify_false_fallback_vs_true_gap(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            journal = Path(tmp) / "gaps.jsonl"
            rc1 = cgl.main(
                [
                    "record",
                    "--journal",
                    str(journal),
                    "--cli",
                    "gh",
                    "--source",
                    "fallback-exec",
                    "--command-shape",
                    "gh run list -R modootoday/arks --token ghp_SECRET987654321",
                    "--arks-version",
                    "2.0.1",
                ]
            )
            self.assertEqual(rc1, 0)
            rc2 = cgl.main(
                [
                    "record",
                    "--journal",
                    str(journal),
                    "--cli",
                    "arks",
                    "--source",
                    "arks-error",
                    "--command-shape",
                    "arks magic --unknown-flag foo",
                    "--error-sig",
                    "unknown option --unknown-flag",
                    "--arks-version",
                    "2.0.1",
                ]
            )
            self.assertEqual(rc2, 0)

            raw_text = journal.read_text(encoding="utf-8")
            self.assertNotIn("ghp_SECRET987654321", raw_text)
            rows = [json.loads(line) for line in raw_text.splitlines() if line.strip()]
            self.assertEqual(len(rows), 2)

            caps = {"version": "2.0.1", "available": True, "commands": {"run", "pr", "issue", "api"}}
            gh_entry = cgl.classify_entry(rows[0], caps, {}, {}, subhelp_probe=lambda subs: True)
            self.assertEqual(gh_entry["classification"], "false-fallback-ux")

            arks_entry = cgl.classify_entry(rows[1], caps, {}, {}, subhelp_probe=lambda subs: False)
            self.assertEqual(arks_entry["classification"], "true-gap")

    def test_live_arks_support_overrides_stale_matrix_out_of_scope(self) -> None:
        entry = {
            "cli": "gh",
            "surface": "hub",
            "peer_cli": "gh",
            "source": "fallback-exec",
            "command_shape": "gh run list -R <arg>",
            "arks_version": "2.0.1",
        }
        caps = {"version": "2.0.1", "available": True, "commands": {"run"}}
        stale_gh_matrix = {
            "run list": {"phase": "out-of-scope", "arks_hub_target": "OUT", "notes": "historical ADR"}
        }
        res = cgl.classify_entry(entry, caps, stale_gh_matrix, {}, subhelp_probe=lambda subs: True)
        self.assertEqual(res["classification"], "false-fallback-ux")

    def test_promote_merges_hit_count_and_preserves_sort_order(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            ledger = Path(tmp) / "command-gap-ledger.csv"
            rc = cgl.main(
                [
                    "promote",
                    "--ledger",
                    str(ledger),
                    "--gap-id",
                    "cli:hub:z-new",
                    "--surface",
                    "hub",
                    "--peer-cli",
                    "gh",
                    "--command-shape",
                    "arks z-new",
                    "--classification",
                    "true-gap",
                    "--arks-version",
                    "2.0.1",
                    "--sot-ref",
                    "sot:root/cli-surface",
                    "--notes",
                    "First sighting",
                ]
            )
            self.assertEqual(rc, 0)

            rc = cgl.main(
                [
                    "promote",
                    "--ledger",
                    str(ledger),
                    "--gap-id",
                    "cli:git:a-first",
                    "--surface",
                    "git-compat",
                    "--peer-cli",
                    "git",
                    "--command-shape",
                    "arks a-first",
                    "--classification",
                    "true-gap",
                    "--arks-version",
                    "2.0.1",
                    "--sot-ref",
                    "sot:root/cli-git-help-matrix",
                    "--notes",
                    "Earlier alphabetically",
                ]
            )
            self.assertEqual(rc, 0)

            rc = cgl.main(
                [
                    "promote",
                    "--ledger",
                    str(ledger),
                    "--gap-id",
                    "cli:hub:z-new",
                    "--surface",
                    "hub",
                    "--peer-cli",
                    "gh",
                    "--command-shape",
                    "arks z-new",
                    "--classification",
                    "true-gap",
                    "--arks-version",
                    "2.0.2",
                    "--count",
                    "2",
                    "--sot-ref",
                    "sot:root/cli-surface",
                    "--notes",
                    "Recurred",
                ]
            )
            self.assertEqual(rc, 0)

            loaded = cgl.load_ledger(ledger)
            self.assertEqual([r["gap_id"] for r in loaded], ["cli:git:a-first", "cli:hub:z-new"])
            self.assertEqual(loaded[1]["hit_count"], "3")
            self.assertEqual(loaded[1]["first_seen_version"], "2.0.1")
            self.assertEqual(loaded[1]["last_seen_version"], "2.0.2")
            self.assertEqual(cgl.check_ledger(ledger), [])

    def test_check_live_ledger_passes_and_invalid_rows_fail(self) -> None:
        self.assertEqual(cgl.check_ledger(cgl.DEFAULT_LEDGER), [])

        with tempfile.TemporaryDirectory() as tmp:
            bad = Path(tmp) / "bad.csv"
            bad.write_text(
                "\n".join(
                    [
                        ",".join(cgl.CSV_COLUMNS),
                        "cli:hub:b-row,hub,gh,arks b,true-gap,fixed,2.0.1,2.0.1,1,sot:root/nonexistent,,Missing tracking and broken sot",
                        "cli:hub:a-row,hub,gh,arks a,invalid-class,open,2.0.1,2.0.1,0,sot:root/cli-surface,,C:\\Users\\bob \ud55c\uae00",
                    ]
                )
                + "\n",
                encoding="utf-8",
                newline="\n",
            )
            errs = cgl.check_ledger(bad)
            joined = "\n".join(errs)
            self.assertIn("not sorted ascending", joined)
            self.assertIn("sot_ref target missing", joined)
            self.assertIn("requires non-empty tracking_ref", joined)
            self.assertIn("invalid classification", joined)
            self.assertIn("hit_count must be >= 1", joined)
            self.assertIn("hygiene failure", joined)

    def test_resolve_arks_bin_prefers_cargo_dev_over_npm(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cargo_fake = Path(tmp) / "cargo_arks.exe"
            npm_fake = Path(tmp) / "npm_arks.exe"
            cargo_fake.write_text("", encoding="utf-8")
            npm_fake.write_text("", encoding="utf-8")
            orig_cargo, orig_npm = cgl.CARGO_WIN_ARKS, cgl.NPM_WIN_ARKS
            orig_env = cgl.os.environ.pop("ARKS_BIN", None)
            try:
                cgl.CARGO_WIN_ARKS = cargo_fake
                cgl.NPM_WIN_ARKS = npm_fake
                self.assertEqual(cgl.resolve_arks_bin(), str(cargo_fake))
                cargo_fake.unlink()
                self.assertEqual(cgl.resolve_arks_bin(), str(npm_fake))
            finally:
                cgl.CARGO_WIN_ARKS = orig_cargo
                cgl.NPM_WIN_ARKS = orig_npm
                if orig_env is not None:
                    cgl.os.environ["ARKS_BIN"] = orig_env

    def test_promote_closes_existing_open_row_with_tracking_ref(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            ledger = Path(tmp) / "command-gap-ledger.csv"
            rc = cgl.main(
                [
                    "promote",
                    "--ledger",
                    str(ledger),
                    "--gap-id",
                    "ux:hub:test-close",
                    "--surface",
                    "hub",
                    "--peer-cli",
                    "gh",
                    "--command-shape",
                    "arks hub --help",
                    "--raw-shape",
                    "--classification",
                    "false-fallback-ux",
                    "--status",
                    "open",
                    "--arks-version",
                    "2.0.1",
                    "--count",
                    "3",
                    "--sot-ref",
                    "sot:root/arks-hub-gh-command-matrix",
                    "--notes",
                    "Initially missing from help",
                ]
            )
            self.assertEqual(rc, 0)

            rc = cgl.main(
                [
                    "promote",
                    "--ledger",
                    str(ledger),
                    "--gap-id",
                    "ux:hub:test-close",
                    "--surface",
                    "hub",
                    "--peer-cli",
                    "gh",
                    "--command-shape",
                    "arks hub --help",
                    "--raw-shape",
                    "--classification",
                    "false-fallback-ux",
                    "--status",
                    "fixed",
                    "--arks-version",
                    "2.0.1",
                    "--count",
                    "0",
                    "--sot-ref",
                    "sot:root/arks-hub-gh-command-matrix",
                    "--tracking-ref",
                    "#717",
                    "--notes",
                    "Closed by #717",
                ]
            )
            self.assertEqual(rc, 0)

            loaded = cgl.load_ledger(ledger)
            self.assertEqual(len(loaded), 1)
            self.assertEqual(loaded[0]["status"], "fixed")
            self.assertEqual(loaded[0]["hit_count"], "3")
            self.assertEqual(loaded[0]["tracking_ref"], "#717")
            self.assertEqual(loaded[0]["notes"], "Closed by #717")
            self.assertEqual(cgl.check_ledger(ledger), [])

    def test_normalize_command_shape_collapses_args_and_guards_flags(self) -> None:
        shape = cgl.normalize_command_shape("git grep -n foo a b c d")
        self.assertEqual(shape, "git grep -n <args...>")

    def test_classify_entry_detects_missing_long_flag_via_help_text(self) -> None:
        entry = {
            "cli": "gh",
            "surface": "hub",
            "peer_cli": "gh",
            "source": "fallback-exec",
            "command_shape": "gh secret set <arg> --org <arg> --visibility <arg>",
            "arks_version": "2.0.1",
        }
        caps = {"version": "2.0.1", "available": True, "commands": {"secret"}}
        help_without_vis = "USAGE:\n  arks secret set <name> [-b <body>] [-R owner/repo] [-o <org>]"
        res = cgl.classify_entry(
            entry,
            caps,
            {},
            {},
            subhelp_probe=lambda subs: True,
            help_text_probe=lambda subs: help_without_vis,
        )
        self.assertEqual(res["classification"], "true-gap")
        self.assertIn("--visibility", res["suggestion"])

    def test_classify_entry_annotates_already_fixed_ledger_row(self) -> None:
        entry = {
            "cli": "gh",
            "surface": "hub",
            "peer_cli": "gh",
            "source": "fallback-exec",
            "command_shape": "gh run view <arg> --log-failed",
            "arks_version": "2.0.1",
        }
        caps = {"version": "2.0.1", "available": True, "commands": {"run"}}
        ledger_rows = [
            {
                "gap_id": "cli:hub:run-view-log-zip",
                "command_shape": "arks run view <run-id> --log|--log-failed",
                "status": "fixed",
                "tracking_ref": "#712",
            }
        ]
        res = cgl.classify_entry(
            entry,
            caps,
            {},
            {},
            subhelp_probe=lambda subs: True,
            help_text_probe=lambda subs: "USAGE: arks run view <run-id> [--log] [--log-failed]",
            ledger_rows=ledger_rows,
        )
        self.assertEqual(res["ledger_status"], "fixed")
        self.assertEqual(res["tracking_ref"], "#712")

    def test_normalize_and_extract_preserve_subcommands_after_git_globals(self) -> None:
        self.assertEqual(
            cgl.normalize_command_shape("git -C D:\\workspace\\arks --no-pager status --short"),
            "git -C <arg> --no-pager status --short",
        )
        self.assertEqual(
            cgl.extract_subcommand_tokens("git -C <arg> --no-pager status --short"),
            ("git", ["status"]),
        )
        self.assertEqual(
            cgl.normalize_command_shape("git --git-dir=/tmp/repo.git -c user.name=Alice log -n 5"),
            "git --git-dir=<arg> -c <arg> log -n <arg>",
        )
        self.assertEqual(
            cgl.extract_subcommand_tokens("git --git-dir=<arg> -c <arg> log -n <arg>"),
            ("git", ["log"]),
        )

    def test_classify_git_plumbing_matrix_verified_vs_unknown_and_legacy_c(self) -> None:
        caps = {"version": "2.0.2", "available": True, "commands": {"status", "log"}}
        git_matrix = {
            "update-index": {"survey_status": "Verified", "arks_status_target": "must-implement"},
            "commit-tree": {"survey_status": "Verified", "arks_status_target": "must-implement"},
        }

        plumbing = cgl.classify_entry(
            {
                "cli": "git",
                "surface": "git-compat",
                "peer_cli": "git",
                "source": "fallback-exec",
                "command_shape": "git update-index --cacheinfo <arg>",
                "arks_version": "2.0.2",
            },
            caps,
            {},
            git_matrix,
            subhelp_probe=lambda subs: True,
        )
        self.assertEqual(plumbing["classification"], "false-fallback-ux")

        legacy_c = cgl.classify_entry(
            {
                "cli": "git",
                "surface": "git-compat",
                "peer_cli": "git",
                "source": "fallback-exec",
                "command_shape": "git -C <arg> --short",
                "arks_version": "2.0.2",
            },
            caps,
            {},
            git_matrix,
            subhelp_probe=lambda subs: True,
        )
        self.assertEqual(legacy_c["classification"], "false-fallback-ux")

        unknown = cgl.classify_entry(
            {
                "cli": "git",
                "surface": "git-compat",
                "peer_cli": "git",
                "source": "fallback-exec",
                "command_shape": "git nonexistent-cmd --foo",
                "arks_version": "2.0.2",
            },
            caps,
            {},
            git_matrix,
            subhelp_probe=lambda subs: True,
        )
        self.assertEqual(unknown["classification"], "true-gap")


if __name__ == "__main__":
    unittest.main()
