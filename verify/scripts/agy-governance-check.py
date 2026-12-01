#!/usr/bin/env python3
"""Portable governance sweep, pre-push gate, and PR hygiene checker for agy sessions.

Implements the executable checks defined in:
- .spec/sot/agy-automated-development.sot.md
- .spec/sot/autonomous-operation.sot.md
- .spec/adr/20261119220000-commit-history-playpilot-h1-h7.adr.md
- .spec/adr/20261128035000-agy-parallel-governance-and-branch-taxonomy.adr.md

Subcommands:
  sweep      Run Step 0 pre-flight sweep against origin/main and GitHub open PRs.
  gate       Run portable local pre-push gate on <base>..HEAD.
  pr-check   Validate agy PR Parallel Lease header, lane/hot-file isolation, and PR cap.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import pathlib
import re
import subprocess
import sys
import time
from typing import Any

OWNER_IDENTITY = "Choi Won <1237913+myso-kr@users.noreply.github.com>"
BRANCH_RE = re.compile(
    r"^agy/(feat|fix|refactor|docs|test|verify|gov|int|revert)/[a-z0-9][a-z0-9-]{2,47}$"
)
LONG_LIVED_BRANCH_RE = re.compile(r"^(main|v[0-9].*|release/.+)$")
CC_RE = re.compile(
    r"^(feat|fix|docs|style|refactor|perf|test|build|ci|chore|revert)(\([a-z0-9._/-]+\))?!?: .+$"
)
FORBIDDEN_PREFIX_RE = re.compile(r"^(WIP\b|fixup!|squash!|amend!)", re.IGNORECASE)
HANGUL_RE = re.compile(r"[\uAC00-\uD7A3\u1100-\u11FF\u3130-\u318F]")
FORBIDDEN_TRAILER_RE = re.compile(
    r"^(Signed-off-by:|Co-authored-by:(?!.*@users\.noreply\.github\.com)|https?://claude\.ai/|Session:)",
    re.IGNORECASE | re.MULTILINE,
)
SPEC_ID_RE = re.compile(r"^id:\s*(\S+)\s*$", re.MULTILINE)
WIKI_LINK_RE = re.compile(r"\[\[((?:sot|plan|adr|research):root/[^\]|]+)\]\]")
REL_ID_RE = re.compile(r"^\s+-\s+((?:sot|plan|adr|research):root/\S+)\s*$", re.MULTILINE)
HOME_PATH_RE = re.compile(r"(?:/home/[a-z0-9._-]+/modootoday|/(?:Users)/[A-Za-z0-9._-]+/)")

ALLOWED_LANES = {
    "L-core",
    "L-cli",
    "L-remote",
    "L-hub",
    "L-serve",
    "L-agent",
    "L-verify",
    "L-docs",
    "L-security",
    "L-gov",
}

HOT_FILES = {
    "Cargo.toml",
    "Cargo.lock",
    "crates/arks/src/cmd/mod.rs",
    "crates/arks/src/cmd/git_dispatch.rs",
    "crates/arks/src/cmd/porcelain_opts.rs",
    "verify/fixtures/cli-flag-corpus/build-fixture.sh",
    ".spec/sot/program-roadmap.sot.md",
    ".spec/sot/production-residual-register.sot.md",
    ".spec/plan/20261124000000-autonomous-operation-queue.plan.md",
    "docs/completion.md",
    "AGENTS.md",
    ".spec/README.md",
}

DENY_EDIT_PREFIXES = (
    ".claude/settings",
    ".cursor/hooks",
    ".spec.local/",
    ".env",
)

DEFAULT_MAX_OPEN_AGENT_PRS_PER_BASE = 3
DEFAULT_MAX_OPEN_AGENT_PRS_TOTAL = 6
MAX_OPEN_AGENT_PRS = DEFAULT_MAX_OPEN_AGENT_PRS_PER_BASE

_ENGINE: dict[str, Any] = {
    "vcs_bin": os.environ.get("ARKS_MAINT_VCS_BIN", "git") or "git",
    "forge_bin": os.environ.get("ARKS_MAINT_FORGE_BIN", "gh") or "gh",
    "dogfood_log": os.environ.get("ARKS_DOGFOOD_LOG") or None,
    "dogfood_wave": os.environ.get("ARKS_DOGFOOD_WAVE", "routine") or "routine",
}


def configure_engine(
    *,
    vcs_bin: str | None = None,
    forge_bin: str | None = None,
    dogfood_log: str | None = None,
    dogfood_wave: str | None = None,
) -> None:
    if vcs_bin:
        _ENGINE["vcs_bin"] = vcs_bin
    if forge_bin:
        _ENGINE["forge_bin"] = forge_bin
    if dogfood_log is not None:
        _ENGINE["dogfood_log"] = dogfood_log or None
    if dogfood_wave:
        _ENGINE["dogfood_wave"] = dogfood_wave


def _is_arks_binary(bin_path: str) -> bool:
    name = os.path.basename(bin_path).lower()
    return name in ("arks", "arks.exe") or name.startswith("arks-")


def _append_dogfood_log(entry: dict[str, Any]) -> None:
    log_path = _ENGINE.get("dogfood_log")
    if not log_path:
        return
    p = pathlib.Path(log_path)
    p.parent.mkdir(parents=True, exist_ok=True)
    with p.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry, sort_keys=False) + "\n")


def run_engine(
    role: str,
    args: list[str],
    *,
    check: bool = True,
) -> subprocess.CompletedProcess[str]:
    if role == "vcs":
        bin_path = str(_ENGINE["vcs_bin"])
        personality = "git"
    elif role == "forge":
        bin_path = str(_ENGINE["forge_bin"])
        personality = "gh"
    else:
        raise ValueError(f"unknown engine role: {role}")

    env = os.environ.copy()
    if _is_arks_binary(bin_path):
        env["ARKS_PERSONALITY"] = personality

    cmd = [bin_path, *args]
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, text=True, capture_output=True, env=env)
    elapsed_ms = round((time.perf_counter() - t0) * 1000.0, 2)

    _append_dogfood_log(
        {
            "ts": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "wave": _ENGINE["dogfood_wave"],
            "suite": "D4-governance",
            "level": "D4",
            "personality": personality,
            "binary": bin_path,
            "argv": args,
            "exit_code": proc.returncode,
            "duration_ms": elapsed_ms,
            "max_rss_kb": None,
            "oracle_exit_code": None,
            "oracle_match": None,
            "fallback_used": False,
            "friction_id": None,
            "severity": None,
            "stderr_excerpt": (proc.stderr or "").strip()[:300],
        }
    )

    if check and proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n{proc.stderr.strip()}"
        )
    return proc


def run_vcs(args: list[str], *, check: bool = True) -> str:
    return run_engine("vcs", args, check=check).stdout.strip()


def run_forge(args: list[str], *, check: bool = True) -> str:
    return run_engine("forge", args, check=check).stdout.strip()


def load_release_lines_config(
    manifest_path: pathlib.Path | None = None,
) -> tuple[list[str], int, int]:
    """Return (active_branches, max_per_base, max_total) from .github/release-lines.json."""
    path = manifest_path or pathlib.Path(".github/release-lines.json")
    raw_text: str | None = None
    if path.is_file():
        try:
            raw_text = path.read_text(encoding="utf-8")
        except OSError:
            raw_text = None
    elif manifest_path is None:
        proc = run_engine("vcs", ["show", "origin/main:.github/release-lines.json"], check=False)
        if proc.returncode == 0 and proc.stdout.strip():
            raw_text = proc.stdout
    if not raw_text:
        return ["main"], DEFAULT_MAX_OPEN_AGENT_PRS_PER_BASE, DEFAULT_MAX_OPEN_AGENT_PRS_TOTAL
    try:
        data = json.loads(raw_text)
    except json.JSONDecodeError:
        return ["main"], DEFAULT_MAX_OPEN_AGENT_PRS_PER_BASE, DEFAULT_MAX_OPEN_AGENT_PRS_TOTAL

    branches = [
        str(line["branch"])
        for line in data.get("lines", [])
        if isinstance(line, dict) and line.get("branch") and line.get("status") != "eol"
    ]
    if not branches:
        branches = ["main"]
    gov = data.get("governance", {})
    max_per_base = int(
        gov.get("max_open_agent_prs_per_base", DEFAULT_MAX_OPEN_AGENT_PRS_PER_BASE)
    )
    max_total = int(
        gov.get("max_open_agent_prs_total", DEFAULT_MAX_OPEN_AGENT_PRS_TOTAL)
    )
    return branches, max_per_base, max_total


def analyze_open_prs_by_base(
    open_prs: list[dict[str, Any]],
    *,
    max_per_base: int = DEFAULT_MAX_OPEN_AGENT_PRS_PER_BASE,
    max_total: int = DEFAULT_MAX_OPEN_AGENT_PRS_TOTAL,
) -> dict[str, Any]:
    """Compute per-base-branch agent PR counts, lane locks, hot-file locks, and violations."""
    agent_prs = [
        pr for pr in open_prs if pr.get("headRefName", "").startswith(("agy/", "claude/"))
    ]
    agent_prs_by_base: dict[str, list[int]] = {}
    lanes_in_use: dict[str, list[int]] = {}
    hot_files_in_use: dict[str, list[int]] = {}
    conflicting: list[int] = []

    for pr in open_prs:
        num = int(pr["number"])
        base = pr.get("baseRefName") or "main"
        if pr.get("headRefName", "").startswith(("agy/", "claude/")):
            agent_prs_by_base.setdefault(base, []).append(num)
        if pr.get("mergeable") == "CONFLICTING":
            conflicting.append(num)
        lane = parse_lease_field(pr.get("body", ""), "Lane")
        if lane:
            lanes_in_use.setdefault(f"{base}:{lane}", []).append(num)
        for fobj in pr.get("files", []):
            path = fobj.get("path", "") if isinstance(fobj, dict) else str(fobj)
            if path in HOT_FILES:
                hot_files_in_use.setdefault(f"{base}:{path}", []).append(num)

    errors: list[str] = []
    if conflicting:
        errors.append(f"conflicting open PR(s): {conflicting}")
    if len(agent_prs) > max_total:
        errors.append(
            f"open agent PR count ({len(agent_prs)}) exceeds repo-wide cap ({max_total})"
        )
    for base, nums in sorted(agent_prs_by_base.items()):
        if len(nums) > max_per_base:
            errors.append(
                f"open agent PR count on '{base}' ({len(nums)}) exceeds per-base cap ({max_per_base}): {nums}"
            )
    for scoped_hf, nums in sorted(hot_files_in_use.items()):
        if len(nums) > 1:
            errors.append(f"concurrent hot-file edit on {scoped_hf} across PRs {nums}")
    for scoped_lane, nums in sorted(lanes_in_use.items()):
        if len(nums) > 1:
            errors.append(f"concurrent ownership lane {scoped_lane} across PRs {nums}")

    return {
        "agent_prs": agent_prs,
        "agent_prs_by_base": agent_prs_by_base,
        "lanes_in_use": lanes_in_use,
        "hot_files_in_use": hot_files_in_use,
        "conflicting": conflicting,
        "errors": errors,
    }


def run(cmd: list[str], *, check: bool = True) -> str:
    if cmd and cmd[0] == "git":
        return run_vcs(cmd[1:], check=check)
    if cmd and cmd[0] == "gh":
        return run_forge(cmd[1:], check=check)
    proc = subprocess.run(cmd, text=True, capture_output=True)
    if check and proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n{proc.stderr.strip()}"
        )
    return proc.stdout.strip()


def parse_lease_field(body: str, label: str) -> str | None:
    pattern = re.compile(
        rf"^\s*-\s*\*\*{re.escape(label)}:\*\*\s*(.+?)\s*$",
        re.IGNORECASE | re.MULTILINE,
    )
    match = pattern.search(body or "")
    return match.group(1).strip() if match else None


def gh_json(args: list[str]) -> Any:
    return json.loads(run_forge(args))


def list_remote_branches(repo: str | None) -> list[str]:
    if repo:
        data = gh_json(["api", f"repos/{repo}/branches", "--paginate"])
        return sorted(b["name"] for b in data)
    proc = run_engine("vcs", ["ls-remote", "--heads", "origin"], check=False)
    if proc.returncode == 0 and proc.stdout.strip():
        out: list[str] = []
        for line in proc.stdout.splitlines():
            parts = line.split("\t")
            if len(parts) == 2 and parts[1].startswith("refs/heads/"):
                out.append(parts[1].removeprefix("refs/heads/"))
        return sorted(out)
    data = gh_json(["api", "repos/{owner}/{repo}/branches", "--paginate"])
    return sorted(b["name"] for b in data)


def cmd_sweep(args: argparse.Namespace) -> int:
    repo = args.repo
    repo_flags = ["-R", repo] if repo else []
    active_branches, max_per_base, max_total = load_release_lines_config()

    if not args.no_fetch:
        for branch in active_branches:
            run_vcs(
                ["fetch", "origin", f"+refs/heads/{branch}:refs/remotes/origin/{branch}"],
                check=False,
            )

    remote_branches = list_remote_branches(repo)

    open_prs = gh_json(
        [
            "pr",
            "list",
            *repo_flags,
            "--state",
            "open",
            "--limit",
            "100",
            "--json",
            "number,title,baseRefName,headRefName,isDraft,mergeable,mergeStateStatus,labels,body,files",
        ]
    )

    open_heads = {pr["headRefName"] for pr in open_prs}
    orphans = [
        b
        for b in sorted(remote_branches)
        if not LONG_LIVED_BRANCH_RE.match(b) and b not in open_heads
    ]

    analysis = analyze_open_prs_by_base(
        open_prs, max_per_base=max_per_base, max_total=max_total
    )
    agent_prs = analysis["agent_prs"]
    agent_prs_by_base = analysis["agent_prs_by_base"]
    lanes_in_use = analysis["lanes_in_use"]
    hot_files_in_use = analysis["hot_files_in_use"]
    conflicting = analysis["conflicting"]

    red_by_branch: dict[str, list[dict[str, Any]]] = {}
    for branch in active_branches:
        runs = gh_json(
            [
                "run",
                "list",
                *repo_flags,
                "--branch",
                branch,
                "--limit",
                "15",
                "--json",
                "workflowName,headSha,status,conclusion,createdAt",
            ]
        )
        # Check only the latest non-cancelled run per workflow per branch so a
        # superseded run cancelled by back-to-back merges does not trigger a false red.
        latest_by_workflow: dict[str, dict[str, Any]] = {}
        for r in runs:
            wf = r.get("workflowName", "")
            if wf in latest_by_workflow:
                continue
            if r.get("conclusion") == "cancelled":
                continue
            latest_by_workflow[wf] = r

        reds = [
            r
            for r in latest_by_workflow.values()
            if r.get("conclusion") not in (None, "", "success", "skipped", "neutral")
        ]
        if reds:
            red_by_branch[branch] = reds

    port_conflicts = gh_json(
        [
            "issue",
            "list",
            *repo_flags,
            "--state",
            "open",
            "--label",
            "port-conflict",
            "--limit",
            "50",
            "--json",
            "number,title,url",
        ]
    )
    security_trackers = gh_json(
        [
            "issue",
            "list",
            *repo_flags,
            "--state",
            "open",
            "--label",
            "security-tracking",
            "--limit",
            "50",
            "--json",
            "number,title,url",
        ]
    )

    red_main = red_by_branch.get("main", [])
    report = {
        "active_lines": active_branches,
        "remote_branches": sorted(remote_branches),
        "orphan_branches": orphans,
        "open_prs_total": len(open_prs),
        "open_agent_prs": len(agent_prs),
        "open_agent_prs_by_base": agent_prs_by_base,
        "max_open_agent_prs_per_base": max_per_base,
        "max_open_agent_prs_total": max_total,
        "conflicting_prs": conflicting,
        "lanes_in_use": lanes_in_use,
        "hot_files_in_use": hot_files_in_use,
        "red_main_runs": red_main,
        "red_runs_by_branch": red_by_branch,
        "open_port_conflicts": port_conflicts,
        "open_security_trackers": security_trackers,
    }

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print("== agy Step 0 Multi-Line Pre-Flight Sweep ==")
        print(f"Active lines ({len(active_branches)}): {', '.join(active_branches)}")
        print(f"Remote branches ({len(remote_branches)}): {', '.join(sorted(remote_branches))}")
        print(f"Orphan branches ({len(orphans)}): {', '.join(orphans) if orphans else 'none'}")
        print(
            f"Open PRs: {len(open_prs)} total / {len(agent_prs)} agent "
            f"(cap: {max_per_base}/base, {max_total} total; by base: {agent_prs_by_base if agent_prs_by_base else 'none'})"
        )
        print(f"Conflicting PRs: {conflicting if conflicting else 'none'}")
        print(f"Lanes in use (base:lane): {lanes_in_use if lanes_in_use else 'none'}")
        print(f"Hot files in use (base:path): {hot_files_in_use if hot_files_in_use else 'none'}")
        red_summary = {b: len(rs) for b, rs in red_by_branch.items()}
        print(f"Red runs by active line: {red_summary if red_summary else 'none'}")
        print(
            f"Open cross-line issues: {len(security_trackers)} security-tracking, "
            f"{len(port_conflicts)} port-conflict"
        )

    errors: list[str] = []
    for branch, reds in sorted(red_by_branch.items()):
        errors.append(f"{branch} has {len(reds)} failing recent workflow run(s)")
    if orphans:
        errors.append(f"orphan remote branch(es) without open PR: {', '.join(orphans)}")
    errors.extend(analysis["errors"])

    if errors and args.strict:
        for err in errors:
            print(f"FAIL: {err}", file=sys.stderr)
        return 1
    if errors:
        for err in errors:
            print(f"WARN: {err}", file=sys.stderr)
    else:
        print("OK: clean multi-line pre-flight state")
    return 0


def check_specfold_links(changed_files: list[str], errors: list[str]) -> None:
    spec_root = pathlib.Path(".spec")
    if not spec_root.is_dir():
        return
    all_ids: set[str] = set()
    for md in spec_root.rglob("*.md"):
        text = md.read_text(encoding="utf-8", errors="ignore")
        m = SPEC_ID_RE.search(text)
        if m:
            all_ids.add(m.group(1))

    for fpath in changed_files:
        if not fpath.startswith(".spec/") or not fpath.endswith(".md"):
            continue
        p = pathlib.Path(fpath)
        if not p.exists():
            continue
        text = p.read_text(encoding="utf-8")
        for ref in WIKI_LINK_RE.findall(text):
            if ref not in all_ids:
                errors.append(f"broken Specfold wiki link [[{ref}]] in {fpath}")
        for ref in REL_ID_RE.findall(text):
            if ref not in all_ids:
                errors.append(f"broken Specfold rel reference {ref} in {fpath}")
        if text.startswith("---\n") and "governs:" in text:
            parts = text.split("---\n", 2)
            if len(parts) >= 2:
                in_gov = False
                for line in parts[1].splitlines():
                    if line.strip() == "governs:":
                        in_gov = True
                        continue
                    if in_gov:
                        if line.startswith("    - "):
                            target = line.strip()[2:].strip()
                            if not pathlib.Path(target).exists():
                                errors.append(f"missing governed path {target} in {fpath}")
                        else:
                            in_gov = False


def cmd_gate(args: argparse.Namespace) -> int:
    errors: list[str] = []
    base = args.base

    branch = run(["git", "rev-parse", "--abbrev-ref", "HEAD"])
    if LONG_LIVED_BRANCH_RE.match(branch):
        errors.append(
            f"HEAD is on protected branch '{branch}'; agy work must run on agy/<lane>/<slug>"
        )
    elif not args.allow_any_branch and not BRANCH_RE.match(branch):
        errors.append(
            f"branch '{branch}' does not match required pattern agy/<lane>/<slug>"
        )

    if not args.allow_dirty:
        status = run(["git", "status", "--porcelain"])
        if status:
            errors.append("working tree is not clean; commit or stash changes before pushing")

    rev_range = f"{base}..HEAD"
    merges = run(["git", "rev-list", "--merges", rev_range])
    if merges:
        errors.append(f"merge commit(s) found in {rev_range}: {merges.splitlines()}")

    commits = run(["git", "rev-list", rev_range]).splitlines()
    if not commits:
        errors.append(f"no commits in range {rev_range}")

    for sha in commits:
        short = sha[:7]
        author = run(["git", "show", "-s", "--format=%an <%ae>", sha])
        committer = run(["git", "show", "-s", "--format=%cn <%ce>", sha])
        subj = run(["git", "show", "-s", "--format=%s", sha])
        body = run(["git", "show", "-s", "--format=%b", sha])

        if author != OWNER_IDENTITY:
            errors.append(f"{short}: invalid author '{author}' (expected '{OWNER_IDENTITY}')")
        if committer != OWNER_IDENTITY:
            errors.append(
                f"{short}: invalid committer '{committer}' (expected '{OWNER_IDENTITY}')"
            )
        if len(subj) > 72:
            errors.append(f"{short}: subject exceeds 72 chars ({len(subj)}): {subj}")
        if not CC_RE.match(subj):
            errors.append(f"{short}: subject is not Conventional Commits: {subj}")
        if FORBIDDEN_PREFIX_RE.match(subj):
            errors.append(f"{short}: forbidden commit prefix in subject: {subj}")
        if HANGUL_RE.search(subj + "\n" + body):
            errors.append(f"{short}: Hangul found in commit message")
        if FORBIDDEN_TRAILER_RE.search(body):
            errors.append(f"{short}: forbidden trailer found in commit body")
        diff_tree = run(["git", "diff-tree", "--no-commit-id", "--name-only", "-r", sha])
        if not diff_tree:
            errors.append(f"{short}: empty commit is forbidden (H3)")

    changed = run(["git", "diff", "--name-only", f"{base}...HEAD"]).splitlines()
    for fpath in changed:
        for prefix in DENY_EDIT_PREFIXES:
            if fpath.startswith(prefix):
                errors.append(f"forbidden path modified: {fpath}")
        p = pathlib.Path(fpath)
        if not p.exists() or p.is_dir():
            continue
        raw = p.read_bytes()
        if b"\x00" in raw:
            continue
        text = raw.decode("utf-8", errors="ignore")
        if HANGUL_RE.search(text):
            errors.append(f"Hangul found in tracked file: {fpath}")
        if HOME_PATH_RE.search(text):
            errors.append(f"local user home path found in tracked file: {fpath}")
        if fpath == "README.md" or (fpath.startswith("docs/") and fpath.endswith(".md")):
            raw_wiki = re.findall(r"\[\[(?:sot|plan|adr|research|evidence):[^\]]+\]\]", text)
            if raw_wiki:
                errors.append(
                    f"raw Specfold wiki link(s) in public doc {fpath}: {raw_wiki[:3]}"
                )

    check_specfold_links(changed, errors)

    touches_rust = any(
        f.startswith("crates/") or f in ("Cargo.toml", "Cargo.lock") for f in changed
    )
    if args.rust or (touches_rust and not args.skip_rust):
        for rust_cmd in (
            ["cargo", "fmt", "--all", "--", "--check"],
            ["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
            ["cargo", "test", "--workspace"],
        ):
            print(f"Running: {' '.join(rust_cmd)}")
            proc = subprocess.run(rust_cmd)
            if proc.returncode != 0:
                errors.append(f"Rust check failed: {' '.join(rust_cmd)}")
                break

    if errors:
        print("FAIL: portable pre-push gate found issues:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(
        f"PASS: portable pre-push gate green "
        f"(branch={branch}, commits={len(commits)}, files={len(changed)})"
    )
    return 0


def cmd_pr_check(args: argparse.Namespace) -> int:
    errors: list[str] = []
    repo_flags = ["-R", args.repo] if args.repo else []
    _, max_per_base, max_total = load_release_lines_config()

    body = args.body
    head_ref = args.head_ref
    base_ref = args.base_ref
    pr_number = args.pr_number

    if pr_number is not None and (body is None or head_ref is None or base_ref is None):
        pr_data = gh_json(
            [
                "pr",
                "view",
                str(pr_number),
                *repo_flags,
                "--json",
                "baseRefName,headRefName,body,files",
            ]
        )
        base_ref = base_ref or pr_data.get("baseRefName", "main")
        head_ref = head_ref or pr_data.get("headRefName", "")
        body = body if body is not None else pr_data.get("body", "")
        pr_files = [f.get("path", "") for f in pr_data.get("files", [])]
    else:
        base_ref = base_ref or "main"
        pr_files = args.files or []

    if head_ref and head_ref.startswith("agy/"):
        if not BRANCH_RE.match(head_ref):
            errors.append(
                f"PR head branch '{head_ref}' does not match agy/<lane>/<slug>"
            )
        for field in ("Runtime", "Tier", "Lane", "Hot files touched", "Base tip"):
            val = parse_lease_field(body or "", field)
            if not val:
                errors.append(f"PR body missing Parallel Lease field '**{field}:**'")
        lane = parse_lease_field(body or "", "Lane")
        if lane and lane not in ALLOWED_LANES:
            errors.append(
                f"PR body Lane '{lane}' not in allowed set {sorted(ALLOWED_LANES)}"
            )
        if "## Verification" not in (body or ""):
            errors.append("PR body missing '## Verification' section")
        if "## Class" not in (body or "") and "## Level" not in (body or ""):
            errors.append("PR body missing '## Class' section")
        if HANGUL_RE.search(body or ""):
            errors.append("PR body contains Hangul (English-only rule 05)")

    if args.check_open_prs:
        open_prs = gh_json(
            [
                "pr",
                "list",
                *repo_flags,
                "--state",
                "open",
                "--limit",
                "100",
                "--json",
                "number,baseRefName,headRefName,body,files",
            ]
        )
        agent_prs = [
            p for p in open_prs if p["headRefName"].startswith(("agy/", "claude/"))
        ]
        if len(agent_prs) > max_total:
            errors.append(
                f"open agent PR count ({len(agent_prs)}) exceeds repo-wide cap ({max_total})"
            )
        same_base_agent_prs = [
            p for p in agent_prs if (p.get("baseRefName") or "main") == base_ref
        ]
        if len(same_base_agent_prs) > max_per_base:
            errors.append(
                f"open agent PR count on '{base_ref}' ({len(same_base_agent_prs)}) "
                f"exceeds per-base cap ({max_per_base})"
            )

        my_lane = parse_lease_field(body or "", "Lane")
        my_hot = {f for f in pr_files if f in HOT_FILES}
        for other in open_prs:
            if pr_number is not None and other["number"] == pr_number:
                continue
            other_base = other.get("baseRefName") or "main"
            if other_base != base_ref:
                # Per-base lock scoping: PRs targeting distinct release lines do not collide.
                continue
            other_lane = parse_lease_field(other.get("body", ""), "Lane")
            if my_lane and other_lane and my_lane == other_lane:
                errors.append(
                    f"lane collision on '{base_ref}': {my_lane} is also claimed by open PR #{other['number']}"
                )
            other_hot = {
                f.get("path", "")
                for f in other.get("files", [])
                if f.get("path", "") in HOT_FILES
            }
            overlap = sorted(my_hot & other_hot)
            if overlap:
                errors.append(
                    f"hot-file collision on '{base_ref}' with open PR #{other['number']}: {', '.join(overlap)}"
                )

    if errors:
        print("FAIL: agy PR hygiene check found issues:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(f"PASS: agy PR hygiene check green (base={base_ref}, head={head_ref or 'n/a'})")
    return 0


def _add_engine_args(p: argparse.ArgumentParser) -> None:
    p.add_argument(
        "--vcs-bin",
        default=None,
        help="VCS executable path (default: $ARKS_MAINT_VCS_BIN or git; sets ARKS_PERSONALITY=git for arks)",
    )
    p.add_argument(
        "--forge-bin",
        default=None,
        help="Forge executable path (default: $ARKS_MAINT_FORGE_BIN or gh; sets ARKS_PERSONALITY=gh for arks)",
    )
    p.add_argument(
        "--dogfood-log",
        default=None,
        help="Optional JSONL path to record every VCS/forge invocation (default: $ARKS_DOGFOOD_LOG)",
    )
    p.add_argument(
        "--dogfood-wave",
        default=None,
        help="Telemetry wave label (default: $ARKS_DOGFOOD_WAVE or routine)",
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="agy automated-development governance checker")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_sweep = sub.add_parser("sweep", help="Step 0 multi-line pre-flight sweep")
    p_sweep.add_argument("--repo", default=None, help="GitHub owner/repo override")
    p_sweep.add_argument("--no-fetch", action="store_true", help="Skip git fetch of active lines")
    p_sweep.add_argument("--json", action="store_true", help="Emit JSON output")
    p_sweep.add_argument("--strict", action="store_true", help="Exit 1 on any sweep finding")
    _add_engine_args(p_sweep)
    p_sweep.set_defaults(func=cmd_sweep)

    p_gate = sub.add_parser("gate", help="Portable local pre-push gate")
    p_gate.add_argument("--base", default="origin/main", help="Base ref for commit range")
    p_gate.add_argument("--rust", action="store_true", help="Force Rust fmt/clippy/test run")
    p_gate.add_argument("--skip-rust", action="store_true", help="Skip Rust checks")
    p_gate.add_argument("--allow-dirty", action="store_true", help="Allow dirty working tree")
    p_gate.add_argument("--allow-any-branch", action="store_true", help="Skip agy/* branch check")
    _add_engine_args(p_gate)
    p_gate.set_defaults(func=cmd_gate)

    p_pr = sub.add_parser("pr-check", help="Validate agy PR lease and per-base overlap")
    p_pr.add_argument("--repo", default=None, help="GitHub owner/repo override")
    p_pr.add_argument("--pr-number", type=int, default=None, help="Pull request number")
    p_pr.add_argument("--base-ref", default=None, help="Target base branch name")
    p_pr.add_argument("--head-ref", default=None, help="Head branch name")
    p_pr.add_argument("--body", default=None, help="Pull request body text")
    p_pr.add_argument("--files", nargs="*", default=None, help="Changed file paths")
    p_pr.add_argument(
        "--check-open-prs",
        action="store_true",
        help="Check per-base open PR cap, lane collisions, and hot-file collisions via gh",
    )
    _add_engine_args(p_pr)
    p_pr.set_defaults(func=cmd_pr_check)

    args = parser.parse_args()
    configure_engine(
        vcs_bin=args.vcs_bin,
        forge_bin=args.forge_bin,
        dogfood_log=args.dogfood_log,
        dogfood_wave=args.dogfood_wave,
    )
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
