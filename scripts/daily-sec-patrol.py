#!/usr/bin/env python3
"""Layer 1 Deterministic Daily S-sec Patrol for modootoday/arks.

Stdlib-only Python 3 control-plane script (never invoked by product crates).
Runs across every active release line declared in .github/release-lines.json to:
  1. Scan Cargo.lock dependencies against api.osv.dev (OSV CVE-0 check) and
     create/update/close the central security-tracking issue.
  2. Inspect the latest post-merge `ci` workflow run on each active branch:
     - Retry first-attempt transient failures once (`gh run rerun --failed`).
     - Open/update a `ci-regression` issue on persistent failures (`attempt >= 2`),
       and close it automatically once the branch returns green.
  3. Discover verified actionable issues (`security-tracking`, `port-conflict`,
     `ci-regression`, and maintainer-applied `agy-approved`) through a strict
     collaborator-permission trust gate (prompt-injection defense).
  4. Deduplicate against in-flight PRs (`Fixes #N` / `Closes #N` / `Resolves #N`)
     and enforce multi-line open agent PR caps before signaling `needs_agent`.

Zero-cost idle guarantee: emits `needs_agent=false` when all branches are clean
and no verified actionable items remain, skipping Layer 2 Gemini API calls.

Cite: .spec/sot/multi-line-maintenance-and-session-topology.sot.md (§5)
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import pathlib
import re
import subprocess
import sys
import time
import urllib.request
from typing import Any, Callable

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = REPO_ROOT / ".github" / "release-lines.json"
USER_AGENT = "modootoday-arks-daily-sec-patrol/1.0 (https://github.com/modootoday/arks)"

CARGO_PKG_RE = re.compile(
    r'\[\[package\]\]\s+name\s*=\s*"([^"]+)"\s+version\s*=\s*"([^"]+)"(?:\s+source\s*=\s*"([^"]+)")?',
    re.MULTILINE,
)
ISSUE_FIX_RE = re.compile(r"\b(?:fixes|closes|resolves)\s+#(\d+)\b", re.IGNORECASE)
AGENT_BRANCH_RE = re.compile(r"^(?:agy|claude)/")

TRUSTED_BOT_LOGINS = {
    "github-actions[bot]",
    "app/github-actions",
    "dependabot[bot]",
    "app/dependabot",
}
TRUSTED_PERMISSIONS = {"admin", "maintain", "write"}
INTERNAL_TRACKER_LABELS = {"security-tracking", "port-conflict", "ci-regression"}
SECURITY_TRACKER_MARKER = "<!-- arks:central-security-radar-tracker -->"

CATEGORY_PRIORITY = {
    "security-tracking": 0,
    "ci-regression": 1,
    "dirty-pr": 2,
    "red-pr": 2,
    "port-conflict": 3,
    "agy-approved": 4,
}

REQUIRED_CHECK_NAMES = {
    "lint (fmt + clippy)",
    "test (ubuntu-24.04)",
    "test (windows-2025)",
    "test (macos-15)",
    "msrv (1.88)",
    "msrv (1.89)",
    "History",
    "Public surface",
    "check / Port policy",
}
FAILED_CONCLUSIONS = {
    "FAILURE",
    "TIMED_OUT",
    "ACTION_REQUIRED",
    "STARTUP_FAILURE",
}

PORT_CONFLICT_MARKER_RE = re.compile(
    r"<!--\s*arks:port-conflict:pr-(\d+):to-([^\s]+)\s*-->"
)
PORT_SOURCE_COMMITS_RE = re.compile(
    r"^\s*-\s*\*\*Source Commits\s*\(\d+\):\*\*\s*(.+?)\s*$",
    re.IGNORECASE | re.MULTILINE,
)
PORT_FAILING_COMMIT_RE = re.compile(
    r"^\s*-\s*\*\*Failing Commit:\*\*\s*`([0-9a-f]{7,40})`",
    re.IGNORECASE | re.MULTILINE,
)
PR_LANE_RE = re.compile(
    r"^\s*-\s*\*\*Lane:\*\*\s*(L-[a-z0-9-]+)\s*$",
    re.IGNORECASE | re.MULTILINE,
)
PORT_BRANCH_RE = re.compile(r"^agy/fix/port-(\d+)-to-[a-z0-9-]+$")
PORTS_SRC_RE = re.compile(r"\bports\s+#(\d+)\b", re.IGNORECASE)


def ci_regression_marker(branch: str) -> str:
    return f"<!-- arks:ci-regression:{branch} -->"


def extract_label_names(labels: list[Any] | None) -> set[str]:
    out: set[str] = set()
    for lbl in labels or []:
        name = str(lbl.get("name") or "") if isinstance(lbl, dict) else str(lbl or "")
        if name:
            out.add(name)
    return out


def parse_pr_lane(body: str) -> str | None:
    m = PR_LANE_RE.search(body or "")
    return m.group(1).strip() if m else None


def is_pr_conflicting(pr: dict[str, Any]) -> bool:
    mergeable = str(pr.get("mergeable") or "").upper()
    merge_state = str(pr.get("mergeStateStatus") or "").upper()
    return mergeable == "CONFLICTING" or merge_state == "DIRTY"


def find_failed_required_checks(pr: dict[str, Any]) -> list[dict[str, str]]:
    """Return completed failed required checks on a PR; [] if any required check is still running."""
    rollup = pr.get("statusCheckRollup")
    if not isinstance(rollup, list) or not rollup:
        return []
    latest_by_name: dict[str, dict[str, Any]] = {}
    for entry in rollup:
        if not isinstance(entry, dict):
            continue
        name = str(entry.get("name") or entry.get("context") or "").strip()
        if name not in REQUIRED_CHECK_NAMES:
            continue
        latest_by_name[name] = entry

    failed: list[dict[str, str]] = []
    for name, entry in sorted(latest_by_name.items()):
        if "status" in entry:
            status = str(entry.get("status") or "").upper()
            if status != "COMPLETED":
                return []
            conclusion = str(entry.get("conclusion") or "").upper()
            if conclusion in FAILED_CONCLUSIONS:
                failed.append(
                    {
                        "name": name,
                        "conclusion": conclusion,
                        "details_url": str(entry.get("detailsUrl") or ""),
                    }
                )
        else:
            state = str(entry.get("state") or "").upper()
            if state in {"PENDING", "EXPECTED"}:
                return []
            if state in {"FAILURE", "ERROR"}:
                failed.append(
                    {
                        "name": name,
                        "conclusion": state,
                        "details_url": str(entry.get("targetUrl") or ""),
                    }
                )
    return failed


def parse_port_conflict_metadata(body: str) -> dict[str, Any]:
    text = body or ""
    source_pr: int | None = None
    target_branch: str | None = None
    m_marker = PORT_CONFLICT_MARKER_RE.search(text)
    if m_marker:
        source_pr = int(m_marker.group(1))
        target_branch = m_marker.group(2).strip()
    commits: list[str] = []
    m_commits = PORT_SOURCE_COMMITS_RE.search(text)
    if m_commits:
        commits = re.findall(r"`([0-9a-f]{7,40})`", m_commits.group(1))
    if not commits:
        m_fail = PORT_FAILING_COMMIT_RE.search(text)
        if m_fail:
            commits = [m_fail.group(1)]
    return {
        "source_pr": source_pr,
        "target_branch": target_branch,
        "all_commits": commits,
    }


def _is_trusted_s_sec_pr(pr: dict[str, Any]) -> tuple[bool, set[str], str]:
    if pr.get("isCrossRepository") is True:
        return False, set(), ""
    head = str(pr.get("headRefName") or "")
    if not AGENT_BRANCH_RE.match(head):
        return False, set(), head
    labels = extract_label_names(pr.get("labels"))
    if "needs-owner" in labels:
        return False, labels, head
    lane = parse_pr_lane(str(pr.get("body") or ""))
    if "auto-port" not in labels and lane != "L-security" and not PORT_BRANCH_RE.match(head):
        return False, labels, head
    return True, labels, head


def build_dirty_pr_items(open_prs: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Synthesize P2 dirty-pr self-healing items for conflicting same-repo S-sec/auto-port PRs."""
    items: list[dict[str, Any]] = []
    for pr in open_prs:
        if not is_pr_conflicting(pr):
            continue
        ok, labels, head = _is_trusted_s_sec_pr(pr)
        if not ok:
            continue
        pr_num = int(pr["number"])
        base = str(pr.get("baseRefName") or "main")
        text = f"{pr.get('title') or ''}\n{pr.get('body') or ''}"
        linked_issues = sorted({int(m) for m in ISSUE_FIX_RE.findall(text)})
        src_pr_match = PORT_BRANCH_RE.match(head) or PORTS_SRC_RE.search(text)
        source_pr = int(src_pr_match.group(1)) if src_pr_match else None
        items.append(
            {
                "kind": "dirty-pr",
                "number": pr_num,
                "priority": CATEGORY_PRIORITY["dirty-pr"],
                "category": "dirty-pr",
                "title": str(pr.get("title") or f"Conflicting PR #{pr_num}"),
                "url": str(pr.get("url") or ""),
                "labels": sorted(labels),
                "target_branch": base,
                "head_branch": head,
                "head_sha": str(pr.get("headRefOid") or ""),
                "linked_issues": linked_issues,
                "source_pr": source_pr,
                "trust_source": "open_s_sec_pr",
                "body_excerpt": str(pr.get("body") or "")[:1200],
            }
        )
    items.sort(key=lambda item: (item["priority"], item["number"]))
    return items


def build_red_pr_items(open_prs: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Synthesize P2 red-pr self-healing items for CI-failing same-repo S-sec/auto-port PRs."""
    items: list[dict[str, Any]] = []
    for pr in open_prs:
        if is_pr_conflicting(pr):
            continue
        ok, labels, head = _is_trusted_s_sec_pr(pr)
        if not ok:
            continue
        failed_checks = find_failed_required_checks(pr)
        if not failed_checks:
            continue
        pr_num = int(pr["number"])
        base = str(pr.get("baseRefName") or "main")
        text = f"{pr.get('title') or ''}\n{pr.get('body') or ''}"
        linked_issues = sorted({int(m) for m in ISSUE_FIX_RE.findall(text)})
        src_pr_match = PORT_BRANCH_RE.match(head) or PORTS_SRC_RE.search(text)
        source_pr = int(src_pr_match.group(1)) if src_pr_match else None
        items.append(
            {
                "kind": "red-pr",
                "number": pr_num,
                "priority": CATEGORY_PRIORITY["red-pr"],
                "category": "red-pr",
                "title": str(pr.get("title") or f"Failing PR #{pr_num}"),
                "url": str(pr.get("url") or ""),
                "labels": sorted(labels),
                "target_branch": base,
                "head_branch": head,
                "head_sha": str(pr.get("headRefOid") or ""),
                "linked_issues": linked_issues,
                "source_pr": source_pr,
                "failed_checks": failed_checks,
                "queued_same_base_conflicts": [],
                "trust_source": "open_s_sec_pr",
                "body_excerpt": str(pr.get("body") or "")[:1200],
            }
        )
    items.sort(key=lambda item: (item["priority"], item["number"]))
    return items


def compute_healthy_occupied_lanes(
    open_prs: list[dict[str, Any]],
) -> dict[tuple[str, str], list[int]]:
    """Map (base_branch, lane) -> [pr_numbers] for non-conflicting, non-self-healing-red open PRs."""
    occupied: dict[tuple[str, str], list[int]] = {}
    for pr in open_prs:
        labels = extract_label_names(pr.get("labels"))
        if is_pr_conflicting(pr):
            continue
        if "needs-owner" not in labels and find_failed_required_checks(pr):
            continue
        base = str(pr.get("baseRefName") or "main")
        lane = parse_pr_lane(str(pr.get("body") or ""))
        if not lane:
            if "auto-port" in labels or PORT_BRANCH_RE.match(str(pr.get("headRefName") or "")):
                lane = "L-security"
        if lane:
            occupied.setdefault((base, lane), []).append(int(pr["number"]))
    return occupied


def run_cmd(cmd: list[str], *, check: bool = True) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(cmd, cwd=str(REPO_ROOT), text=True, capture_output=True)
    if check and proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"stdout: {proc.stdout.strip()}\nstderr: {proc.stderr.strip()}"
        )
    return proc


def gh_json(args: list[str], retries: int = 3) -> Any:
    last_err: Exception | None = None
    for attempt in range(retries):
        try:
            return json.loads(run_cmd(["gh", *args]).stdout)
        except (RuntimeError, json.JSONDecodeError) as exc:
            last_err = exc
            if attempt + 1 < retries:
                time.sleep(2 * (attempt + 1))
    assert last_err is not None
    raise last_err


def load_manifest(path: pathlib.Path | str | None = None) -> dict[str, Any]:
    manifest_path = pathlib.Path(path) if path else DEFAULT_MANIFEST
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(data, dict) or not isinstance(data.get("lines"), list):
        raise ValueError(f"invalid release-lines manifest: {manifest_path}")
    return data


def active_lines(manifest: dict[str, Any]) -> list[dict[str, Any]]:
    return [line for line in manifest.get("lines", []) if line.get("status") != "eol"]


def parse_cargo_lock_crates(lock_text: str) -> dict[str, set[str]]:
    crates: dict[str, set[str]] = {}
    for name, version, source in CARGO_PKG_RE.findall(lock_text):
        if source and "crates.io-index" in source:
            crates.setdefault(name, set()).add(version)
    return crates


def query_osv_batch(packages: list[tuple[str, str]]) -> dict[tuple[str, str], list[str]]:
    out: dict[tuple[str, str], list[str]] = {}
    if not packages:
        return out
    chunk_size = 500
    for idx in range(0, len(packages), chunk_size):
        chunk = packages[idx : idx + chunk_size]
        payload = {
            "queries": [
                {"package": {"name": name, "ecosystem": "crates.io"}, "version": ver}
                for name, ver in chunk
            ]
        }
        req = urllib.request.Request(
            "https://api.osv.dev/v1/querybatch",
            data=json.dumps(payload).encode("utf-8"),
            headers={
                "User-Agent": USER_AGENT,
                "Content-Type": "application/json",
                "Accept": "application/json",
            },
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=30) as resp:
            data = json.loads(resp.read().decode("utf-8"))
        for pair, result in zip(chunk, data.get("results", [])):
            vulns = [str(v.get("id", "unknown")) for v in result.get("vulns", [])]
            if vulns:
                out[pair] = sorted(set(vulns))
    return out


def classify_ci_run(latest_run: dict[str, Any] | None) -> str:
    """Classify the latest non-cancelled post-merge CI run for an active branch."""
    if not latest_run:
        return "none"
    status = str(latest_run.get("status") or "").lower()
    if status != "completed":
        return "in_progress"
    conclusion = str(latest_run.get("conclusion") or "").lower()
    if conclusion in {"success", "skipped", "neutral"}:
        return "green"
    if conclusion in {"failure", "timed_out"}:
        attempt = int(latest_run.get("attempt") or 1)
        return "retry_transient" if attempt < 2 else "persistent_failure"
    return "other"


def find_in_flight_issue_numbers(open_prs: list[dict[str, Any]]) -> set[int]:
    referenced: set[int] = set()
    for pr in open_prs:
        text = f"{pr.get('title') or ''}\n{pr.get('body') or ''}"
        for match in ISSUE_FIX_RE.findall(text):
            referenced.add(int(match))
    return referenced


def count_open_agent_prs(open_prs: list[dict[str, Any]]) -> tuple[int, dict[str, int]]:
    total = 0
    by_base: dict[str, int] = {}
    for pr in open_prs:
        head = str(pr.get("headRefName") or "")
        if AGENT_BRANCH_RE.match(head):
            total += 1
            base = str(pr.get("baseRefName") or "unknown")
            by_base[base] = by_base.get(base, 0) + 1
    return total, by_base


def filter_actionable_issues(
    *,
    candidates: list[dict[str, Any]],
    in_flight_issues: set[int],
    permission_lookup: Callable[[str], str],
    occupied_lanes: dict[tuple[str, str], list[int]] | None = None,
    open_agent_prs_by_base: dict[str, int] | None = None,
    max_agent_prs_per_base: int | None = None,
    dirty_pr_items: list[dict[str, Any]] | None = None,
    red_pr_items: list[dict[str, Any]] | None = None,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Apply trust-gating, deduplication, lane arbitration, and priority ranking."""
    seen: set[int] = set()
    dirty_copies = [dict(item) for item in (dirty_pr_items or [])]
    red_copies: list[dict[str, Any]] = []
    red_by_base: dict[str, list[dict[str, Any]]] = {}
    for item in red_pr_items or []:
        copy = dict(item)
        copy["queued_same_base_conflicts"] = list(item.get("queued_same_base_conflicts") or [])
        red_copies.append(copy)
        base_key = str(copy.get("target_branch") or "")
        if base_key:
            red_by_base.setdefault(base_key, []).append(copy)

    actionable: list[dict[str, Any]] = dirty_copies + red_copies
    skipped: list[dict[str, Any]] = []
    dirty_bases = {str(item.get("target_branch") or "") for item in dirty_copies if item.get("target_branch")}
    red_bases = set(red_by_base.keys())
    occupied = occupied_lanes or {}
    by_base = open_agent_prs_by_base or {}

    for issue in candidates:
        number = int(issue["number"])
        if number in seen:
            continue
        seen.add(number)

        labels = {str(lbl) for lbl in issue.get("labels", [])}
        author = str(issue.get("author_login") or "")
        approved_by = str(issue.get("agy_approved_by") or "")

        if "needs-owner" in labels:
            skipped.append(
                {"number": number, "title": issue.get("title", ""), "reason": "needs_owner"}
            )
            continue

        matched_internal = [lbl for lbl in INTERNAL_TRACKER_LABELS if lbl in labels]
        has_agy_approved = "agy-approved" in labels

        if not matched_internal and not has_agy_approved:
            skipped.append(
                {"number": number, "title": issue.get("title", ""), "reason": "ineligible_labels"}
            )
            continue

        trusted = False
        trust_source = ""
        if matched_internal:
            if author in TRUSTED_BOT_LOGINS:
                trusted = True
                trust_source = f"trusted_bot:{author}"
            elif author and permission_lookup(author) in TRUSTED_PERMISSIONS:
                trusted = True
                trust_source = f"maintainer_author:{author}"

        if not trusted and has_agy_approved:
            if approved_by and permission_lookup(approved_by) in TRUSTED_PERMISSIONS:
                trusted = True
                trust_source = f"maintainer_approved:{approved_by}"

        if not trusted:
            skipped.append(
                {
                    "number": number,
                    "title": issue.get("title", ""),
                    "reason": "untrusted_actor",
                    "author": author,
                    "agy_approved_by": approved_by,
                }
            )
            continue

        if number in in_flight_issues:
            skipped.append(
                {"number": number, "title": issue.get("title", ""), "reason": "in_flight_pr"}
            )
            continue

        eligible_categories = [c for c in CATEGORY_PRIORITY if c in labels]
        primary_category = min(eligible_categories, key=lambda c: CATEGORY_PRIORITY[c])
        priority = CATEGORY_PRIORITY[primary_category]

        target_branch: str | None = None
        source_pr: int | None = None
        all_commits: list[str] = []
        if primary_category == "port-conflict":
            meta = parse_port_conflict_metadata(str(issue.get("body") or ""))
            target_branch = meta["target_branch"]
            source_pr = meta["source_pr"]
            all_commits = meta["all_commits"]
            if target_branch:
                if target_branch in dirty_bases:
                    skipped.append(
                        {
                            "number": number,
                            "title": issue.get("title", ""),
                            "reason": f"preempted_by_dirty_pr:{target_branch}",
                        }
                    )
                    continue
                if target_branch in red_bases:
                    conflict_summary: dict[str, Any] = {
                        "number": number,
                        "title": str(issue.get("title") or ""),
                    }
                    if source_pr is not None:
                        conflict_summary["source_pr"] = source_pr
                    if all_commits:
                        conflict_summary["all_commits"] = all_commits
                    for red_item in red_by_base[target_branch]:
                        red_item["queued_same_base_conflicts"].append(dict(conflict_summary))
                    skipped.append(
                        {
                            "number": number,
                            "title": issue.get("title", ""),
                            "reason": f"preempted_by_red_pr:{target_branch}",
                        }
                    )
                    continue
                holders = occupied.get((target_branch, "L-security"))
                if holders:
                    skipped.append(
                        {
                            "number": number,
                            "title": issue.get("title", ""),
                            "reason": f"lane_occupied:{target_branch}:L-security(#{holders[0]})",
                        }
                    )
                    continue
                if (
                    max_agent_prs_per_base is not None
                    and by_base.get(target_branch, 0) >= max_agent_prs_per_base
                ):
                    skipped.append(
                        {
                            "number": number,
                            "title": issue.get("title", ""),
                            "reason": f"base_pr_cap_reached:{target_branch}",
                        }
                    )
                    continue

        item: dict[str, Any] = {
            "kind": "issue",
            "number": number,
            "priority": priority,
            "category": primary_category,
            "title": str(issue.get("title") or ""),
            "url": str(issue.get("url") or ""),
            "labels": sorted(labels),
            "trust_source": trust_source,
            "body_excerpt": str(issue.get("body") or "")[:2000],
        }
        if target_branch:
            item["target_branch"] = target_branch
        if source_pr is not None:
            item["source_pr"] = source_pr
        if all_commits:
            item["all_commits"] = all_commits
        actionable.append(item)

    for red_item in red_copies:
        red_item["queued_same_base_conflicts"].sort(key=lambda c: c["number"])
    actionable.sort(key=lambda item: (item["priority"], item["number"]))
    return actionable, skipped


def decide_agent_invocation(
    *,
    actionable: list[dict[str, Any]],
    open_agent_prs_total: int,
    max_agent_prs_total: int,
) -> tuple[bool, str]:
    if not actionable:
        return False, "no_actionable_items"
    # P2 dirty-pr / red-pr heals an existing open PR in place without increasing open PR count.
    top_cat = str(actionable[0].get("category") or "")
    if top_cat in {"dirty-pr", "red-pr"}:
        return True, f"{top_cat} self-healing ({len(actionable)} actionable item(s))"
    if open_agent_prs_total >= max_agent_prs_total:
        return (
            False,
            f"agent_pr_cap_reached ({open_agent_prs_total}/{max_agent_prs_total})",
        )
    return True, f"{len(actionable)} verified actionable item(s)"


def resolve_repo_slug(repo_arg: str | None) -> str:
    if repo_arg:
        return repo_arg
    env_repo = os.environ.get("GITHUB_REPOSITORY", "").strip()
    if env_repo:
        return env_repo
    return run_cmd(["gh", "repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"]).stdout.strip()


def make_permission_lookup(repo: str) -> Callable[[str], str]:
    cache: dict[str, str] = {}

    def lookup(login: str) -> str:
        key = login.strip().lower()
        if not key:
            return "none"
        if key in cache:
            return cache[key]
        if key in TRUSTED_BOT_LOGINS:
            cache[key] = "write"
            return "write"
        proc = run_cmd(
            ["gh", "api", f"repos/{repo}/collaborators/{login}/permission", "--jq", ".permission"],
            check=False,
        )
        perm = proc.stdout.strip().lower() if proc.returncode == 0 else "none"
        cache[key] = perm or "none"
        return cache[key]

    return lookup


def lookup_agy_approved_actor(repo: str, issue_number: int) -> str:
    proc = run_cmd(
        ["gh", "api", f"repos/{repo}/issues/{issue_number}/events", "--paginate"],
        check=False,
    )
    if proc.returncode != 0 or not proc.stdout.strip():
        return ""
    try:
        events = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return ""
    actor_login = ""
    for ev in events:
        if ev.get("event") == "labeled" and (ev.get("label") or {}).get("name") == "agy-approved":
            actor_login = str((ev.get("actor") or {}).get("login") or "")
    return actor_login


def scan_osv_across_lines(lines: list[dict[str, Any]]) -> dict[str, list[dict[str, Any]]]:
    lock_by_branch: dict[str, dict[str, set[str]]] = {}
    all_pairs: set[tuple[str, str]] = set()
    for line in lines:
        if not line.get("cve_scan", False):
            continue
        branch = line["branch"]
        run_cmd(["git", "fetch", "origin", f"+refs/heads/{branch}:refs/remotes/origin/{branch}"])
        lock_text = run_cmd(["git", "show", f"origin/{branch}:Cargo.lock"]).stdout
        parsed = parse_cargo_lock_crates(lock_text)
        lock_by_branch[branch] = parsed
        for name, versions in parsed.items():
            for ver in versions:
                all_pairs.add((name, ver))

    osv_hits = query_osv_batch(sorted(all_pairs))
    findings_by_branch: dict[str, list[dict[str, Any]]] = {}
    for branch, crates in lock_by_branch.items():
        branch_hits: list[dict[str, Any]] = []
        for name, versions in sorted(crates.items()):
            for ver in sorted(versions):
                vulns = osv_hits.get((name, ver))
                if vulns:
                    branch_hits.append({"crate": name, "version": ver, "ids": vulns})
        findings_by_branch[branch] = branch_hits
    return findings_by_branch


def sync_security_tracking_issue(
    *,
    repo_flags: list[str],
    findings_by_branch: dict[str, list[dict[str, Any]]],
) -> str | None:
    existing = gh_json(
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
            "number,body,url",
        ]
    )
    tracked = next((i for i in existing if SECURITY_TRACKER_MARKER in (i.get("body") or "")), None)
    vulnerable = {b: hits for b, hits in findings_by_branch.items() if hits}

    if vulnerable:
        lines_md = []
        for branch, hits in sorted(vulnerable.items()):
            desc = ", ".join(
                f"`{h['crate']}@{h['version']}` ({', '.join(h['ids'])})" for h in hits
            )
            lines_md.append(f"- [ ] `{branch}`: {desc}")
        body = (
            f"{SECURITY_TRACKER_MARKER}\n"
            f"Daily S-sec patrol detected OSV vulnerabilities in active release lines.\n\n"
            f"### Remediation Checklist\n"
            + "\n".join(lines_md)
            + "\n\nFix once with `port/all-active` (or target `port/<branch>` labels) so all active "
            f"release lines return to OSV CVE-0.\n"
        )
        if tracked:
            run_cmd(["gh", "issue", "edit", str(tracked["number"]), *repo_flags, "--body", body])
            return str(tracked.get("url") or f"#{tracked['number']}")
        return run_cmd(
            [
                "gh",
                "issue",
                "create",
                *repo_flags,
                "--title",
                "[Security] Multi-branch OSV vulnerability remediation tracker",
                "--label",
                "security-tracking",
                "--label",
                "needs-human",
                "--body",
                body,
            ]
        ).stdout.strip()

    if tracked:
        run_cmd(
            [
                "gh",
                "issue",
                "close",
                str(tracked["number"]),
                *repo_flags,
                "--comment",
                "Daily S-sec patrol confirmed OSV CVE count `0` across all active release lines. Closing tracker.",
            ]
        )
    return None


def inspect_ci_across_lines(
    *,
    repo_flags: list[str],
    branches: list[str],
    auto_rerun: bool,
    manage_issues: bool,
) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    open_ci_issues: list[dict[str, Any]] = []
    if manage_issues:
        open_ci_issues = gh_json(
            [
                "issue",
                "list",
                *repo_flags,
                "--state",
                "open",
                "--label",
                "ci-regression",
                "--limit",
                "50",
                "--json",
                "number,body,url",
            ]
        )

    for branch in branches:
        runs = gh_json(
            [
                "run",
                "list",
                *repo_flags,
                "--workflow",
                "ci",
                "--branch",
                branch,
                "--event",
                "push",
                "--limit",
                "5",
                "--json",
                "databaseId,headSha,status,conclusion,attempt,url,createdAt",
            ]
        )
        latest = next((r for r in runs if r.get("conclusion") != "cancelled"), None)
        state = classify_ci_run(latest)
        action_taken = "none"

        if state == "retry_transient" and auto_rerun and latest:
            proc = run_cmd(
                ["gh", "run", "rerun", str(latest["databaseId"]), *repo_flags, "--failed"],
                check=False,
            )
            action_taken = "reran_failed_jobs" if proc.returncode == 0 else "rerun_failed"

        if manage_issues:
            marker = ci_regression_marker(branch)
            tracked = next((i for i in open_ci_issues if marker in (i.get("body") or "")), None)
            if state == "persistent_failure" and latest:
                body = (
                    f"{marker}\n"
                    f"Persistent post-merge `ci` failure detected on protected branch `{branch}` "
                    f"(attempt `{latest.get('attempt')}`).\n\n"
                    f"- **Branch:** `{branch}`\n"
                    f"- **Commit:** `{latest.get('headSha')}`\n"
                    f"- **Workflow Run:** {latest.get('url')}\n"
                    f"- **Conclusion:** `{latest.get('conclusion')}`\n\n"
                    f"Inspect failed jobs, reproduce minimally, and open a fix PR with appropriate `port/*` labels.\n"
                )
                if tracked:
                    run_cmd(["gh", "issue", "edit", str(tracked["number"]), *repo_flags, "--body", body])
                    action_taken = f"updated_issue:#{tracked['number']}"
                else:
                    url = run_cmd(
                        [
                            "gh",
                            "issue",
                            "create",
                            *repo_flags,
                            "--title",
                            f"[CI Regression] Persistent post-merge CI failure on `{branch}`",
                            "--label",
                            "ci-regression",
                            "--label",
                            "needs-human",
                            "--body",
                            body,
                        ]
                    ).stdout.strip()
                    action_taken = f"created_issue:{url}"
            elif state == "green" and tracked:
                run_cmd(
                    [
                        "gh",
                        "issue",
                        "close",
                        str(tracked["number"]),
                        *repo_flags,
                        "--comment",
                        f"Post-merge `ci` on `{branch}` is green again ({latest.get('url') if latest else 'latest'}). Closing tracker.",
                    ]
                )
                action_taken = f"closed_issue:#{tracked['number']}"

        results.append(
            {
                "branch": branch,
                "state": state,
                "run_id": latest.get("databaseId") if latest else None,
                "head_sha": latest.get("headSha") if latest else None,
                "attempt": latest.get("attempt") if latest else None,
                "url": latest.get("url") if latest else None,
                "action": action_taken,
            }
        )
    return results


def fetch_candidate_issues(
    *,
    repo: str,
    repo_flags: list[str],
    issue_number: int | None,
) -> list[dict[str, Any]]:
    raw_issues: list[dict[str, Any]] = []
    if issue_number is not None:
        item = gh_json(
            [
                "issue",
                "view",
                str(issue_number),
                *repo_flags,
                "--json",
                "number,title,url,body,state,author,labels",
            ]
        )
        if str(item.get("state") or "").upper() == "OPEN":
            raw_issues.append(item)
    else:
        for lbl in ("security-tracking", "port-conflict", "ci-regression", "agy-approved"):
            items = gh_json(
                [
                    "issue",
                    "list",
                    *repo_flags,
                    "--state",
                    "open",
                    "--label",
                    lbl,
                    "--limit",
                    "50",
                    "--json",
                    "number,title,url,body,author,labels",
                ]
            )
            raw_issues.extend(items)

    by_num: dict[int, dict[str, Any]] = {}
    for item in raw_issues:
        num = int(item["number"])
        if num in by_num:
            continue
        labels = [str(l.get("name") or "") for l in item.get("labels", [])]
        author_login = str((item.get("author") or {}).get("login") or "")
        approved_by = lookup_agy_approved_actor(repo, num) if "agy-approved" in labels else ""
        by_num[num] = {
            "number": num,
            "title": str(item.get("title") or ""),
            "url": str(item.get("url") or ""),
            "body": str(item.get("body") or ""),
            "author_login": author_login,
            "labels": labels,
            "agy_approved_by": approved_by,
        }
    return list(by_num.values())


def render_markdown_summary(report: dict[str, Any]) -> str:
    lines = [
        "# Daily `S-sec` Multi-Line Patrol Summary",
        "",
        f"- **Generated (UTC):** `{report['generated_at_utc']}`",
        f"- **Repository:** `{report['repo']}`",
        f"- **Needs Layer 2 Agent:** `{report['needs_agent']}` ({report['agent_decision_reason']})",
        f"- **Open Agent PRs:** `{report['open_agent_prs_total']}/{report['max_agent_prs_total']}`",
        "",
        "## Release Line Health",
        "",
        "| Branch | OSV CVEs | Post-Merge CI | Action |",
        "|---|---:|---|---|",
    ]
    ci_by_branch = {row["branch"]: row for row in report["ci_health"]}
    for branch in report["active_branches"]:
        cves = report["osv_findings"].get(branch, [])
        cve_count = sum(len(h["ids"]) for h in cves)
        ci = ci_by_branch.get(branch, {})
        lines.append(
            f"| `{branch}` | **{cve_count}** | `{ci.get('state', 'n/a')}` | `{ci.get('action', 'none')}` |"
        )
    lines.append("")
    lines.append(f"## Verified Actionable Queue ({len(report['actionable_issues'])})")
    lines.append("")
    if not report["actionable_issues"]:
        lines.append("- None. All lines clean — Layer 2 Gemini API skipped (0 calls).")
    else:
        for item in report["actionable_issues"]:
            lines.append(
                f"- **P{item['priority']} [`{item['category']}`]** #{item['number']} "
                f"({item['title']}) — trust: `{item['trust_source']}` — {item['url']}"
            )
    if report["skipped_issues"]:
        lines.append("")
        lines.append(f"## Skipped / Filtered Issues ({len(report['skipped_issues'])})")
        lines.append("")
        for item in report["skipped_issues"]:
            lines.append(f"- #{item['number']} ({item.get('title', '')}): `{item['reason']}`")
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Daily S-sec multi-line deterministic patrol")
    parser.add_argument("--manifest", default=str(DEFAULT_MANIFEST))
    parser.add_argument("--repo", default=None)
    parser.add_argument("--issue-number", type=int, default=None)
    parser.add_argument("--manage-issues", action="store_true")
    parser.add_argument("--auto-rerun", action="store_true")
    parser.add_argument("--skip-osv", action="store_true")
    parser.add_argument("--out-json", default=None)
    parser.add_argument("--out-md", default=None)
    parser.add_argument("--github-output", default=None)
    args = parser.parse_args()

    manifest = load_manifest(args.manifest)
    lines = active_lines(manifest)
    branches = [line["branch"] for line in lines]
    gov_cfg = manifest.get("governance", {})
    max_total = int(gov_cfg.get("max_open_agent_prs_total", 6))
    max_per_base = int(gov_cfg.get("max_open_agent_prs_per_base", 3))

    repo = resolve_repo_slug(args.repo)
    repo_flags = ["-R", repo]

    osv_findings: dict[str, list[dict[str, Any]]] = {b: [] for b in branches}
    if not args.skip_osv:
        osv_findings = scan_osv_across_lines(lines)
        if args.manage_issues:
            sync_security_tracking_issue(repo_flags=repo_flags, findings_by_branch=osv_findings)

    ci_health = inspect_ci_across_lines(
        repo_flags=repo_flags,
        branches=branches,
        auto_rerun=args.auto_rerun,
        manage_issues=args.manage_issues,
    )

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
            "number,title,body,baseRefName,headRefName,headRefOid,isCrossRepository,"
            "mergeable,mergeStateStatus,statusCheckRollup,labels,url",
        ]
    )
    in_flight = find_in_flight_issue_numbers(open_prs)
    open_agent_total, open_agent_by_base = count_open_agent_prs(open_prs)
    dirty_pr_items = build_dirty_pr_items(open_prs)
    red_pr_items = build_red_pr_items(open_prs)
    occupied_lanes = compute_healthy_occupied_lanes(open_prs)

    candidates = fetch_candidate_issues(
        repo=repo,
        repo_flags=repo_flags,
        issue_number=args.issue_number,
    )
    perm_lookup = make_permission_lookup(repo)
    actionable, skipped = filter_actionable_issues(
        candidates=candidates,
        in_flight_issues=in_flight,
        permission_lookup=perm_lookup,
        occupied_lanes=occupied_lanes,
        open_agent_prs_by_base=open_agent_by_base,
        max_agent_prs_per_base=max_per_base,
        dirty_pr_items=dirty_pr_items if args.issue_number is None else [],
        red_pr_items=red_pr_items if args.issue_number is None else [],
    )

    needs_agent, decision_reason = decide_agent_invocation(
        actionable=actionable,
        open_agent_prs_total=open_agent_total,
        max_agent_prs_total=max_total,
    )
    top_target_branch = (
        str(actionable[0].get("target_branch") or "global") if actionable else "global"
    )

    cve_total = sum(len(h["ids"]) for hits in osv_findings.values() for h in hits)
    persistent_ci = sum(1 for row in ci_health if row["state"] == "persistent_failure")

    report = {
        "generated_at_utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "repo": repo,
        "active_branches": branches,
        "cve_total": cve_total,
        "persistent_ci_failures": persistent_ci,
        "osv_findings": osv_findings,
        "ci_health": ci_health,
        "open_agent_prs_total": open_agent_total,
        "open_agent_prs_by_base": open_agent_by_base,
        "max_agent_prs_per_base": max_per_base,
        "max_agent_prs_total": max_total,
        "occupied_lanes": {f"{b}:{l}": nums for (b, l), nums in sorted(occupied_lanes.items())},
        "dirty_prs": [item["number"] for item in dirty_pr_items],
        "red_prs": [item["number"] for item in red_pr_items],
        "in_flight_issues": sorted(in_flight),
        "actionable_issues": actionable,
        "skipped_issues": skipped,
        "target_branch": top_target_branch,
        "needs_agent": needs_agent,
        "agent_decision_reason": decision_reason,
    }

    md = render_markdown_summary(report)
    print(md)

    if args.out_json:
        p = pathlib.Path(args.out_json)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if args.out_md:
        p = pathlib.Path(args.out_md)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(md, encoding="utf-8")

    summary_file = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_file:
        with open(summary_file, "a", encoding="utf-8") as fh:
            fh.write(md + "\n")

    gh_out = args.github_output or os.environ.get("GITHUB_OUTPUT")
    if gh_out:
        with open(gh_out, "a", encoding="utf-8") as fh:
            fh.write(f"needs_agent={'true' if needs_agent else 'false'}\n")
            fh.write(f"actionable_count={len(actionable)}\n")
            fh.write(f"target_branch={top_target_branch}\n")
            fh.write(f"cve_total={cve_total}\n")
            fh.write(f"persistent_ci_failures={persistent_ci}\n")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
