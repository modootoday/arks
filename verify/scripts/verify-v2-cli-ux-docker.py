#!/usr/bin/env python3
"""Clean-room Docker verification harness for arks v2.0 CLI UX, Adaptive CommandFactory,
Option C Two-Tier Hybrid CLI, OD-1 read-only safety, personality isolation, and Rule 80
user-facing cleanliness (U1..U6).

Intended to run inside Docker (`arks-verify-m1:0.1.0`, stock Git 2.39.5 oracle) against
the compiled release binary (`/usr/local/bin/arks`).
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import time
from typing import Any

FORBIDDEN_TOKENS = (
    "[[sot:",
    "[[adr:",
    "M13 Cd-1",
    "AGENT-003",
    "B4 Docker",
    "Partial; not Claimed",
    "Partial local API",
    "Design ≠ Claimed",
    "design ≠ Claimed",
    "arks track",
)

BOGUS_GIT_MANPAGES = (
    "git-workspace(1)",
    "git-ws(1)",
    "git-sandbox(1)",
    "git-swarm(1)",
    "git-fabric(1)",
    "git-stack(1)",
    "git-history(1)",
    "git-ui(1)",
    "git-kinetic(1)",
    "git-lease(1)",
    "git-sl(1)",
)


def run_cmd(
    bin_path: str,
    args: list[str],
    cwd: pathlib.Path,
    personality: str = "arks",
    extra_env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env.update(
        {
            "ARKS_PERSONALITY": personality,
            "GIT_AUTHOR_NAME": "Cleanroom Verifier",
            "GIT_AUTHOR_EMAIL": "verify@example.com",
            "GIT_COMMITTER_NAME": "Cleanroom Verifier",
            "GIT_COMMITTER_EMAIL": "verify@example.com",
            "ARKS_ACTOR": "cleanroom-verifier",
        }
    )
    if extra_env:
        env.update(extra_env)
    return subprocess.run(
        [bin_path, *args],
        cwd=str(cwd),
        env=env,
        text=True,
        capture_output=True,
        check=False,
    )


def require_ok(proc: subprocess.CompletedProcess[str], label: str) -> str:
    if proc.returncode != 0:
        raise AssertionError(
            f"{label} failed (rc={proc.returncode}):\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return proc.stdout


def assert_clean(text: str, label: str) -> None:
    for tok in FORBIDDEN_TOKENS:
        if tok in text:
            raise AssertionError(f"{label} leaked forbidden internal token {tok!r}:\n{text}")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--arks-bin", default="/usr/local/bin/arks")
    ap.add_argument("--git-bin", default="/usr/bin/git")
    ap.add_argument("--out-json", required=True)
    args = ap.parse_args()
    arks_bin = str(pathlib.Path(args.arks_bin).resolve())
    git_bin = str(pathlib.Path(args.git_bin).resolve())

    t0 = time.monotonic()
    git_ver = subprocess.check_output([git_bin, "--version"], text=True).strip()
    arks_ver = subprocess.check_output(
        [arks_bin, "--version"],
        env={**os.environ, "ARKS_PERSONALITY": "arks"},
        text=True,
    ).strip()
    args.arks_bin = arks_bin
    args.git_bin = git_bin

    checks: dict[str, str] = {}
    metrics: dict[str, Any] = {}

    with tempfile.TemporaryDirectory(prefix="arks-ux-verify-") as td:
        base = pathlib.Path(td)

        # 1. U1: Top help, kinetic umbrella help, and 60+ subcommand --help checks
        top_arks = require_ok(run_cmd(args.arks_bin, ["--help"], base), "arks --help")
        for expected in (
            "Classic Git",
            "Kinetic Daily Flow & Stacks",
            "Multi-Agent Workspaces & Coordination",
            "Kinetic Admin & Advanced",
            "Forge, Self-Hosted Server & Ops",
            "arks help [<command> | --json]",
            "gui (terminal git-gui)",
            "not terminal `gui`",
            "distinct from `sandbox`/`swarm`",
        ):
            assert expected in top_arks, f"arks --help missing {expected!r}"
        assert_clean(top_arks, "arks --help")

        for peer in ("git", "gh"):
            peer_help = require_ok(
                run_cmd(args.arks_bin, ["--help"], base, personality=peer), f"{peer} --help"
            )
            for forbidden in ("Kinetic", "sandbox", "swarm", "revset", "workspace"):
                assert forbidden not in peer_help, f"{peer} --help leaked {forbidden!r}"
            assert_clean(peer_help, f"{peer} --help")

        help_cases = [
            ["kinetic", "--help"],
            ["kinetic", "enable", "--help"],
            ["kinetic", "status", "--help"],
            ["kinetic", "gc-journal", "--help"],
            ["kinetic", "history", "--help"],
            ["sl", "--help"],
            ["draft", "--help"],
            ["next", "--help"],
            ["prev", "--help"],
            ["amend", "--help"],
            ["absorb", "--help"],
            ["split", "--help"],
            ["fold", "--help"],
            ["compose", "--help"],
            ["converge", "--help"],
            ["undo", "--help"],
            ["redo", "--help"],
            ["op", "--help"],
            ["op", "log", "--help"],
            ["op", "restore", "--help"],
            ["op", "revert", "--help"],
            ["conflict", "--help"],
            ["conflict", "list", "--help"],
            ["conflict", "inspect", "--help"],
            ["revset", "--help"],
            ["stack", "--help"],
            ["stack", "submit", "--help"],
            ["stack", "sync", "--help"],
            ["stack", "status", "--help"],
            ["history", "--help"],
            ["history", "status", "--help"],
            ["history", "export", "--help"],
            ["history", "import", "--help"],
            ["history", "sync", "--help"],
            ["ui", "--help"],
            ["workspace", "--help"],
            ["workspace", "spawn", "--help"],
            ["workspace", "exec", "--help"],
            ["workspace", "list", "--help"],
            ["workspace", "remove", "--help"],
            ["workspace", "scan", "--help"],
            ["ws", "--help"],
            ["sandbox", "--help"],
            ["sandbox", "fork", "--help"],
            ["sandbox", "write", "--help"],
            ["sandbox", "commit", "--help"],
            ["sandbox", "eval", "--help"],
            ["sandbox", "promote", "--help"],
            ["sandbox", "discard", "--help"],
            ["sandbox", "list", "--help"],
            ["swarm", "--help"],
            ["swarm", "integrate", "--help"],
            ["fabric", "--help"],
            ["fabric", "sync", "--help"],
            ["fabric", "list", "--help"],
            ["fabric", "recover", "--help"],
            ["lease", "--help"],
            ["lease", "acquire", "--help"],
            ["lease", "grant", "--help"],
            ["lease", "check", "--help"],
            ["lease", "release", "--help"],
            ["lease", "list", "--help"],
            ["lease", "inspect", "--help"],
            ["lease", "expire", "--help"],
            ["init", "--kinetic", "--help"],
            ["clone", "--profile", "core", "--help"],
            ["push", "--onto", "main", "--help"],
            ["log", "--smart", "--help"],
            ["help", "workspace"],
            ["help", "lease"],
            ["help", "history"],
            ["kinetic", "help", "workspace"],
        ]
        for hc in help_cases:
            proc = run_cmd(args.arks_bin, hc, base)
            require_ok(proc, f"arks {' '.join(hc)}")
            both = proc.stdout + "\n" + proc.stderr
            for bogus in BOGUS_GIT_MANPAGES:
                assert bogus not in both, f"arks {' '.join(hc)} emitted bogus {bogus}"
            assert_clean(both, f"arks {' '.join(hc)}")
        metrics["help_cases_verified"] = len(help_cases)
        checks["u1_help_hierarchy_and_nested_subcommands"] = "PASS"

        # 2. U1+U3: `arks help --json` across all 3 personalities
        hj_arks = json.loads(require_ok(run_cmd(args.arks_bin, ["help", "--json"], base), "arks help --json"))
        assert hj_arks["schema"] == "arks-cli-help/v1"
        assert hj_arks["personality"] == "arks"
        assert len(hj_arks["layers"]) >= 6
        assert len(hj_arks["flag_extensions"]) >= 5
        metrics["arks_help_json_commands"] = len(hj_arks["commands"])
        for peer in ("git", "gh"):
            hj_peer = json.loads(
                require_ok(
                    run_cmd(args.arks_bin, ["help", "--json"], base, personality=peer),
                    f"{peer} help --json",
                )
            )
            assert hj_peer["personality"] == peer
            assert hj_peer["flag_extensions"] == []
            assert not any(c["layer"] == "kinetic" for c in hj_peer["commands"])
        checks["u1_u3_help_json_introspection_and_isolation"] = "PASS"

        # 3. U4: OD-1 read-only safety on classic repo
        classic = base / "classic"
        classic.mkdir()
        require_ok(run_cmd(args.arks_bin, ["init", "-b", "main"], classic), "classic init")
        (classic / "a.txt").write_text("classic\n", encoding="utf-8")
        require_ok(run_cmd(args.arks_bin, ["add", "a.txt"], classic), "classic add")
        require_ok(run_cmd(args.arks_bin, ["commit", "-m", "init"], classic), "classic commit")
        sidecar = classic / ".git" / "arks" / "kinetic"
        assert not sidecar.exists()
        assert not (classic / ".git" / "arks" / "v2").exists()
        for ro in (
            ["kinetic", "status", "--json"],
            ["history", "status", "--json"],
            ["sl", "--json"],
            ["revset", "all()", "--json"],
            ["conflict", "list", "--json"],
            ["conflict", "inspect", "--json"],
            ["op", "log", "--json"],
            ["doctor", "--json"],
        ):
            require_ok(run_cmd(args.arks_bin, ro, classic), f"readonly {' '.join(ro)}")
            assert not sidecar.exists(), f"OD-1 violation: {' '.join(ro)} created .git/arks/kinetic"
            assert not (classic / ".git" / "arks" / "v2").exists()
        checks["u4_od1_readonly_safety"] = "PASS"

        # 4. U2+U3: Full Option C umbrella forwarding + 100% --json symmetry + unified lease + git fsck
        repo = base / "kinetic"
        repo.mkdir()
        require_ok(run_cmd(args.arks_bin, ["init", "-b", "main"], repo), "init")
        (repo / "base.txt").write_text("base\n", encoding="utf-8")
        require_ok(run_cmd(args.arks_bin, ["add", "base.txt"], repo), "add")
        require_ok(run_cmd(args.arks_bin, ["commit", "-m", "base"], repo), "commit")

        en = json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "enable", "--json"], repo), "enable"))
        assert en["ok"] and en["enabled"]

        d1 = json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "draft", "-m", "d1", "--json"], repo), "draft d1"))
        assert d1["ok"]
        (repo / "x.txt").write_text("x\n", encoding="utf-8")
        (repo / "y.txt").write_text("y\n", encoding="utf-8")
        am = json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "amend", "-m", "d1xy", "--json"], repo), "amend"))
        assert am["ok"]
        sp = json.loads(
            require_ok(
                run_cmd(args.arks_bin, ["kinetic", "split", "--paths", "x.txt", "-m", "part x", "--json"], repo),
                "split",
            )
        )
        assert sp["ok"]
        assert json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "prev", "--json"], repo), "prev"))["ok"]
        assert json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "next", "--json"], repo), "next"))["ok"]
        fl = json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "fold", "--json"], repo), "fold"))
        assert fl["ok"]
        d2 = json.loads(
            require_ok(run_cmd(args.arks_bin, ["kinetic", "draft", "main", "-m", "d2", "--json"], repo), "draft d2")
        )
        cmp = json.loads(
            require_ok(
                run_cmd(
                    args.arks_bin,
                    ["kinetic", "compose", fl["commit_oid"], d2["commit_oid"], "-m", "mega", "--json"],
                    repo,
                ),
                "compose",
            )
        )
        assert cmp["ok"]
        assert json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "converge", "--json"], repo), "converge"))["ok"]
        assert json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "undo", "--json"], repo), "undo"))["ok"]
        assert json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "redo", "--json"], repo), "redo"))["ok"]
        ops = json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "op", "log", "--json"], repo), "op log"))
        assert len(ops) >= 2
        assert json.loads(
            require_ok(run_cmd(args.arks_bin, ["kinetic", "op", "restore", ops[0]["op_id"], "--json"], repo), "op restore")
        )["ok"]
        assert json.loads(require_ok(run_cmd(args.arks_bin, ["kinetic", "ui", "--check", "--json"], repo), "ui check"))["ok"]
        assert json.loads(
            require_ok(run_cmd(args.arks_bin, ["kinetic", "gc-journal", "--retain", "32", "--json"], repo), "gc-journal")
        )["ok"]

        # workspace == ws == kinetic workspace
        json.loads(
            require_ok(
                run_cmd(
                    args.arks_bin,
                    ["workspace", "spawn", "agent-cr", "--in-memory", "--from", "main", "--json"],
                    repo,
                ),
                "workspace spawn",
            )
        )
        wlist = require_ok(run_cmd(args.arks_bin, ["kinetic", "workspace", "list", "--json"], repo), "ws list")
        assert "agent-cr" in wlist
        assert json.loads(
            require_ok(run_cmd(args.arks_bin, ["ws", "remove", "agent-cr", "--json"], repo), "ws remove")
        )["ok"]

        # unified lease (v1 + v2) + git personality preservation
        assert json.loads(
            require_ok(
                run_cmd(
                    args.arks_bin,
                    ["lease", "grant", "ref:refs/heads/main", "--holder", "ops", "--ttl", "120", "--json"],
                    repo,
                ),
                "lease grant",
            )
        )["ok"]
        assert json.loads(
            require_ok(
                run_cmd(
                    args.arks_bin,
                    ["lease", "acquire", "--path", "src/core", "--holder", "a1", "--ttl", "120", "--intent", "edit", "--json"],
                    repo,
                ),
                "lease acquire",
            )
        )["holder"] == "a1"
        chk = json.loads(
            require_ok(
                run_cmd(
                    args.arks_bin,
                    ["kinetic", "lease", "check", "--path", "src/core", "--holder", "a1", "--json"],
                    repo,
                ),
                "kinetic lease check",
            )
        )
        assert chk["ok"] and not chk["conflicts"]
        both_leases = json.loads(require_ok(run_cmd(args.arks_bin, ["lease", "list", "--json"], repo), "lease list"))
        assert isinstance(both_leases, list)
        assert any(e.get("kind") == "resource" and e.get("holder") == "ops" for e in both_leases)
        assert any(e.get("kind") == "intent" and e.get("holder") == "a1" for e in both_leases)
        require_ok(run_cmd(args.arks_bin, ["lease", "list"], repo, personality="git"), "git lease list")
        checks["u2_u3_umbrella_workspace_lease_and_json_symmetry"] = "PASS"

        # 5. U4 ergonomics: completion, typo suggestions, shim remove, doctor --json
        for shell in ("bash", "zsh", "fish", "powershell"):
            comp = require_ok(run_cmd(args.arks_bin, ["completion", shell], repo), f"completion {shell}")
            for verb in ("kinetic", "history", "workspace", "ws", "sandbox", "swarm", "undo", "revset", "lease"):
                assert verb in comp, f"completion {shell} missing {verb}"
        typo_a = run_cmd(args.arks_bin, ["kinetik"], repo, personality="arks")
        assert typo_a.returncode != 0 and "kinetic" in (typo_a.stdout + typo_a.stderr)
        typo_g = run_cmd(args.arks_bin, ["kinetik"], repo, personality="git")
        assert typo_g.returncode != 0 and "\tkinetic" not in (typo_g.stdout + typo_g.stderr)
        shim_dir = base / "shims"
        require_ok(run_cmd(args.arks_bin, ["shim", "install", "--dir", str(shim_dir)], repo), "shim install")
        require_ok(run_cmd(args.arks_bin, ["shim", "remove", "--dir", str(shim_dir)], repo), "shim remove")
        doc = json.loads(require_ok(run_cmd(args.arks_bin, ["doctor", "--json"], repo), "doctor --json"))
        assert doc["repository"]["kinetic"]["enabled"] is True
        checks["u4_completions_typos_shim_and_doctor"] = "PASS"

        # 6. U5 cleanliness across hub/agent/serve/daemon/refuse surfaces
        for s_args, pers in (
            (["hub", "--help"], "arks"),
            (["hub", "codespace"], "arks"),
            (["agent", "--help"], "arks"),
            (["agent", "provider", "list"], "arks"),
            (["serve", "--help"], "arks"),
            (["serve", "config", "--help"], "arks"),
            (["daemon", "--help"], "arks"),
            (["gitk"], "arks"),
            (["scalar"], "arks"),
            (["sl"], "gh"),
            (["pr"], "git"),
        ):
            p = run_cmd(args.arks_bin, s_args, repo, personality=pers)
            assert_clean(p.stdout + "\n" + p.stderr, f"{pers}: arks {' '.join(s_args)}")
        checks["u5_zero_leaked_governance_tokens"] = "PASS"

        # 7. U6 personality isolation + stock git fsck --full --strict
        for verb in ("kinetic", "sl", "draft", "amend", "absorb", "undo", "revset", "workspace", "ws", "sandbox", "swarm"):
            assert run_cmd(args.arks_bin, [verb], repo, personality="git").returncode != 0
            assert run_cmd(args.arks_bin, [verb], repo, personality="gh").returncode != 0
        assert run_cmd(args.arks_bin, ["history", "status"], repo, personality="git").returncode != 0
        assert run_cmd(args.arks_bin, ["history", "export"], repo, personality="git").returncode != 0
        assert run_cmd(args.arks_bin, ["history"], repo, personality="gh").returncode != 0
        fsck = subprocess.run(
            [args.git_bin, "fsck", "--full", "--strict"],
            cwd=str(repo),
            text=True,
            capture_output=True,
            check=False,
        )
        assert fsck.returncode == 0, f"stock git fsck failed:\n{fsck.stdout}\n{fsck.stderr}"
        checks["u6_personality_isolation_and_git_fsck"] = "PASS"

    receipt = {
        "gate": "v2.0-cli-ux-adaptive-factory-governance",
        "sot": "arks-cli-personality-factory",
        "companion_sot": "arks-v2-nextgen-kinetic-architecture",
        "status": "PASS",
        "in_docker": os.environ.get("ARKS_IN_DOCKER") == "1" or pathlib.Path("/.dockerenv").exists(),
        "arks_version": arks_ver,
        "stock_git_version": git_ver,
        "elapsed_secs": round(time.monotonic() - t0, 2),
        "git_fsck_errors": 0,
        "leaked_internal_tokens": 0,
        "bogus_git_manpage_fallbacks": 0,
        "od1_sidecar_mutations_on_readonly": 0,
        "metrics": metrics,
        "checks": checks,
    }
    out_path = pathlib.Path(args.out_json)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(receipt, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
