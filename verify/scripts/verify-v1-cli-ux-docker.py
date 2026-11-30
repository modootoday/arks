#!/usr/bin/env python3
"""Clean-Room v1.0 CLI UX, Adaptive CommandFactory SSOT & Zero-Kinetic-Leakage Verifier.

Runs end-to-end checks against a compiled `arks` binary (host or inside Docker
clean-room) covering:
  1. `arks` / `git` / `gh` personality isolation and version banners
  2. `arks help --json` (`arks-cli-help/v1`) schema and 7-layer registry SSOT
  3. `HelpMode::Delegated` nested `--help` and `preserve_short_h` (`grep -h`, `show-ref -h`)
  4. Dynamic `arks completion` and personality-filtered typo suggestions
  5. Zero internal Specfold jargon across user-facing CLI help/errors
  6. Fail-closed absence of v2.0 Kinetic commands (`kinetic`, `sl`, `ws`, `sandbox`, `swarm`, `--at-op`)
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import subprocess
import sys
import tempfile

FORBIDDEN_JARGON = (
    "[[sot:",
    "[[adr:",
    "Partial; not Claimed",
    "design ≠ Claimed",
    "M13 Cd-1",
    "AGENT-003",
    "B4 Docker receipt",
)

FORBIDDEN_V2_VERBS = (
    "kinetic",
    "sl",
    "ws",
    "workspace",
    "sandbox",
    "swarm",
    "fabric",
    "stack",
    "draft",
    "absorb",
    "undo",
    "op",
    "revset",
    "compose",
    "converge",
)

EXPECTED_V1_LAYERS = [
    "hub-alias",
    "agent",
    "ops",
    "overlap",
    "forge",
    "serve",
    "git",
]


def run_arks(
    arks_bin: str,
    args: list[str],
    personality: str | None = None,
    cwd: str | None = None,
) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    if personality is None:
        env.pop("ARKS_PERSONALITY", None)
    else:
        env["ARKS_PERSONALITY"] = personality
    return subprocess.run(
        [arks_bin, *args],
        cwd=cwd,
        env=env,
        text=True,
        capture_output=True,
        timeout=30,
    )


def check_clean(label: str, text: str, failures: list[str]) -> None:
    for tok in FORBIDDEN_JARGON:
        if tok in text:
            failures.append(f"{label}: leaked Specfold jargon {tok!r}")
    if "kinetic" in text.lower():
        failures.append(f"{label}: leaked v2.0 Kinetic text into v1.0")


def main() -> int:
    parser = argparse.ArgumentParser(description="Verify v1.0 CLI UX and Adaptive CommandFactory")
    parser.add_argument("--arks-bin", default="target/release/arks", help="Path to arks binary")
    parser.add_argument("--receipt-out", default="", help="Optional JSON receipt output path")
    args = parser.parse_args()

    arks_bin = str(pathlib.Path(args.arks_bin).resolve())
    if not os.path.isfile(arks_bin):
        print(f"FAIL: arks binary not found at {arks_bin}", file=sys.stderr)
        return 2

    failures: list[str] = []
    checks: dict[str, str] = {}

    # 1. Personality top-level --help & --version
    for p, expected in [
        ("arks", "Classic Git"),
        ("git", "usage: git"),
        ("gh", "gh <command> <subcommand> [flags]"),
    ]:
        res = run_arks(arks_bin, ["--help"], personality=p)
        if res.returncode != 0 or expected not in res.stdout:
            failures.append(f"{p} --help failed or missing {expected!r}")
        check_clean(f"{p} --help", res.stdout + res.stderr, failures)
    checks["personality_top_help"] = "PASS" if not failures else "FAIL"

    # 2. help --json (arks-cli-help/v1) across all 3 personalities
    before = len(failures)
    catalog_counts: dict[str, int] = {}
    for p in ("arks", "git", "gh"):
        res = run_arks(arks_bin, ["help", "--json"], personality=p)
        if res.returncode != 0:
            failures.append(f"{p} help --json exited {res.returncode}")
            continue
        check_clean(f"{p} help --json", res.stdout, failures)
        try:
            doc = json.loads(res.stdout)
        except json.JSONDecodeError as exc:
            failures.append(f"{p} help --json invalid JSON: {exc}")
            continue
        if doc.get("schema") != "arks-cli-help/v1":
            failures.append(f"{p} help --json bad schema: {doc.get('schema')!r}")
        if doc.get("layers") != EXPECTED_V1_LAYERS:
            failures.append(f"{p} help --json unexpected layers: {doc.get('layers')!r}")
        names = [c["name"] for c in doc.get("commands", [])]
        catalog_counts[p] = len(names)
        for v2 in FORBIDDEN_V2_VERBS:
            if v2 in names:
                failures.append(f"{p} help --json leaked v2.0 verb {v2!r}")
    checks["help_json_ssot"] = "PASS" if len(failures) == before else "FAIL"

    # 3. Delegated subcommand --help & jargon cleanliness
    before = len(failures)
    for argv, needle in [
        (["lease", "--help"], "grant"),
        (["serve", "--help"], "arks serve"),
        (["serve", "config", "--help"], "arks serve config"),
        (["daemon", "--help"], "--base-path"),
        (["hub", "--help"], "arks hub"),
        (["agent", "--help"], "arks agent"),
    ]:
        res = run_arks(arks_bin, argv, personality="arks")
        combined = res.stdout + res.stderr
        if res.returncode != 0 or needle not in combined:
            failures.append(f"arks {' '.join(argv)} failed or missing {needle!r}")
        check_clean(f"arks {' '.join(argv)}", combined, failures)
    checks["delegated_help_clean"] = "PASS" if len(failures) == before else "FAIL"

    # 4. preserve_short_h (`grep -h`, `show-ref -h`)
    before = len(failures)
    with tempfile.TemporaryDirectory() as td:
        run_arks(arks_bin, ["init"], personality="git", cwd=td)
        (pathlib.Path(td) / "a.txt").write_text("alpha needle\n", encoding="utf-8")
        run_arks(arks_bin, ["add", "a.txt"], personality="git", cwd=td)
        run_arks(
            arks_bin,
            ["-c", "user.name=T", "-c", "user.email=t@example.com", "commit", "-m", "init"],
            personality="git",
            cwd=td,
        )
        g = run_arks(arks_bin, ["grep", "-h", "needle"], personality="git", cwd=td)
        if g.returncode != 0 or g.stdout.strip() != "alpha needle":
            failures.append(f"git grep -h failed: rc={g.returncode} out={g.stdout!r}")
        sr = run_arks(arks_bin, ["show-ref", "-h"], personality="git", cwd=td)
        if sr.returncode != 0 or "usage: git show-ref" not in sr.stdout:
            failures.append(f"git show-ref -h failed: rc={sr.returncode} out={sr.stdout!r}")
    checks["preserve_short_h"] = "PASS" if len(failures) == before else "FAIL"

    # 5. Dynamic completions + personality-filtered typo suggestions
    before = len(failures)
    for sh in ("bash", "zsh", "fish", "powershell"):
        res = run_arks(arks_bin, ["completion", sh], personality="arks")
        if res.returncode != 0 or "lease" not in res.stdout or "doctor" not in res.stdout:
            failures.append(f"completion {sh} missing expected v1.0 commands")
        check_clean(f"completion {sh}", res.stdout, failures)
    typo_a = run_arks(arks_bin, ["doctr"], personality="arks")
    if typo_a.returncode == 0 or "doctor" not in (typo_a.stdout + typo_a.stderr):
        failures.append("arks typo suggestion for `doctr` did not suggest `doctor`")
    typo_g = run_arks(arks_bin, ["doctr"], personality="git")
    if typo_g.returncode == 0 or "\tdoctor" in (typo_g.stdout + typo_g.stderr):
        failures.append("git personality leaked `doctor` suggestion")
    checks["completion_and_typos"] = "PASS" if len(failures) == before else "FAIL"

    # 6. Zero v2.0 Kinetic command / --at-op leakage
    before = len(failures)
    for v2 in FORBIDDEN_V2_VERBS:
        res = run_arks(arks_bin, [v2], personality="arks")
        if res.returncode == 0:
            failures.append(f"v2.0 verb `{v2}` unexpectedly succeeded on v1.0")
    at_op = run_arks(arks_bin, ["--at-op", "1", "status"], personality="arks")
    if at_op.returncode == 0:
        failures.append("--at-op unexpectedly succeeded on v1.0")
    checks["zero_kinetic_leakage"] = "PASS" if len(failures) == before else "FAIL"

    receipt = {
        "schema": "arks-v1-cli-ux-verify/v1",
        "in_docker": os.path.exists("/.dockerenv"),
        "arks_bin": arks_bin,
        "layers": EXPECTED_V1_LAYERS,
        "catalog_counts": catalog_counts,
        "checks": checks,
        "failures": failures,
        "overall_pass": len(failures) == 0,
    }
    if args.receipt_out:
        out_p = pathlib.Path(args.receipt_out)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")

    print(json.dumps(receipt, indent=2))
    return 0 if not failures else 1


if __name__ == "__main__":
    sys.exit(main())
