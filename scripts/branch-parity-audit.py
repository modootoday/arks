#!/usr/bin/env python3
"""Cross-Branch Patch & CVE Parity Auditor for modootoday/arks.

Stdlib-only Python 3 maintainer script (zero external secrets; never invoked by
product crates). Inspects all active release lines declared in
.github/release-lines.json to detect:
  1. Merged fix/security/revert or crate-touching PRs on one active line that
     have neither been ported to, waived from, nor tracked (open PR / conflict
     issue) on other active lines.
  2. Cross-branch Cargo.lock version skew and live OSV.dev CVE discrepancies
     across active release lines (e.g., fixed on v1.0/v2.0 but still present
     on main).

Cite: .spec/sot/multi-line-maintenance-and-session-topology.sot.md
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
import urllib.error
import urllib.request
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = REPO_ROOT / ".github" / "release-lines.json"
USER_AGENT = "modootoday-arks-parity-audit/1.0 (https://github.com/modootoday/arks)"

COMMIT_TYPE_RE = re.compile(r"^([a-z]+)(?:\([^)]*\))?!?:")
PORTS_PR_RE = re.compile(r"\bPorts\s+#(\d+)\b", re.IGNORECASE)
CHERRY_PICKED_RE = re.compile(r"\(cherry picked from commit ([0-9a-f]{7,40})\)")
CARGO_PKG_RE = re.compile(
    r'\[\[package\]\]\s+name\s*=\s*"([^"]+)"\s+version\s*=\s*"([^"]+)"(?:\s+source\s*=\s*"([^"]+)")?',
    re.MULTILINE,
)


def run_cmd(cmd: list[str], *, check: bool = True) -> str:
    proc = subprocess.run(cmd, cwd=str(REPO_ROOT), text=True, capture_output=True)
    if check and proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n{proc.stderr.strip()}"
        )
    return proc.stdout


def gh_json(args: list[str], retries: int = 3) -> Any:
    import time

    last_err: Exception | None = None
    for attempt in range(retries):
        try:
            return json.loads(run_cmd(["gh", *args]))
        except (RuntimeError, json.JSONDecodeError) as exc:
            last_err = exc
            if attempt + 1 < retries:
                time.sleep(2 * (attempt + 1))
    assert last_err is not None
    raise last_err


def load_manifest(path: pathlib.Path | str) -> dict[str, Any]:
    return json.loads(pathlib.Path(path).read_text(encoding="utf-8"))


def parse_cargo_lock_crates(lock_text: str) -> dict[str, set[str]]:
    """Return {crate_name: {version, ...}} for registry crates.io packages."""
    crates: dict[str, set[str]] = {}
    for name, version, source in CARGO_PKG_RE.findall(lock_text):
        if source and "crates.io-index" in source:
            crates.setdefault(name, set()).add(version)
    return crates


def query_osv_batch(packages: list[tuple[str, str]]) -> dict[tuple[str, str], list[str]]:
    """Query api.osv.dev/v1/querybatch for (crate, version) pairs."""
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


def collect_cherry_picked_shas(branch: str, days: int) -> set[str]:
    since = (dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=days)).strftime("%Y-%m-%d")
    out = run_cmd(
        ["git", "log", f"origin/{branch}", f"--since={since}", "--format=%B"],
        check=False,
    )
    shas: set[str] = set()
    for m in CHERRY_PICKED_RE.findall(out):
        shas.add(m)
        shas.add(m[:7])
    return shas


def pr_requires_parity(
    pr: dict[str, Any],
    req_types: set[str],
    req_prefixes: tuple[str, ...],
) -> bool:
    labels = {lbl.get("name", "") for lbl in pr.get("labels", [])}
    if "auto-port" in labels or "dependencies" in labels:
        return False
    title = pr.get("title", "")
    m = COMMIT_TYPE_RE.match(title.strip())
    if m and m.group(1) in req_types:
        return True
    for fobj in pr.get("files", []):
        p = fobj.get("path", "")
        for pref in req_prefixes:
            if (pref.endswith("/") and p.startswith(pref)) or p == pref:
                return True
    return False


def is_ancestor(commit_oid: str, branch: str) -> bool:
    if not commit_oid:
        return False
    proc = subprocess.run(
        ["git", "merge-base", "--is-ancestor", commit_oid, f"origin/{branch}"],
        cwd=str(REPO_ROOT),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return proc.returncode == 0


def pr_is_maintenance(pr: dict[str, Any], req_types: set[str]) -> bool:
    title = pr.get("title", "")
    m = COMMIT_TYPE_RE.match(title.strip())
    if m and m.group(1) in req_types:
        return True
    for fobj in pr.get("files", []):
        if fobj.get("path", "") == "SECURITY.md":
            return True
    return False


def expected_targets_for_pr(
    *,
    base: str,
    labels: set[str],
    active_branches: list[str],
    port_label_to_branch: dict[str, str] | None = None,
    is_maintenance: bool = True,
    feature_frozen_branches: set[str] | None = None,
) -> list[str]:
    """Determine which target branches a merged PR must be audited against."""
    if "port/none" in labels:
        return []
    frozen = feature_frozen_branches or set()
    if "port/all-active" in labels:
        return [
            b
            for b in active_branches
            if b != base and (is_maintenance or b not in frozen)
        ]

    label_map = port_label_to_branch or {f"port/{b}": b for b in active_branches}
    explicit = [
        branch
        for lbl, branch in label_map.items()
        if lbl in labels and branch != base and branch in active_branches
    ]
    if explicit:
        # Preserve active_branches order and deduplicate
        explicit_set = set(explicit)
        return [b for b in active_branches if b in explicit_set]

    # Legacy or unlabeled PRs fall back to auditing against all other eligible active branches
    return [
        b
        for b in active_branches
        if b != base and (is_maintenance or b not in frozen)
    ]


def analyze_pr_parity(
    *,
    active_branches: list[str],
    merged_prs: list[dict[str, Any]],
    open_prs: list[dict[str, Any]],
    conflict_issues: list[dict[str, Any]],
    cherry_picks_by_branch: dict[str, set[str]],
    req_types: set[str],
    req_prefixes: tuple[str, ...],
    ancestor_checker: Any | None = None,
    port_label_to_branch: dict[str, str] | None = None,
    feature_frozen_branches: set[str] | None = None,
) -> list[dict[str, Any]]:
    """Return unported/untracked parity gap entries across active branches."""
    # Map (source_pr_num, target_branch) -> status ("merged", "open", "conflict")
    tracked: dict[tuple[int, str], str] = {}

    for pr in merged_prs:
        base = pr.get("baseRefName", "")
        for src in PORTS_PR_RE.findall(pr.get("body") or ""):
            tracked[(int(src), base)] = f"merged #{pr['number']}"

    for pr in open_prs:
        base = pr.get("baseRefName", "")
        for src in PORTS_PR_RE.findall(pr.get("body") or ""):
            tracked.setdefault((int(src), base), f"open #{pr['number']}")

    conflict_marker_re = re.compile(r"<!-- arks:port-conflict:pr-(\d+):to-([^\s>]+) -->")
    for issue in conflict_issues:
        for src, tgt in conflict_marker_re.findall(issue.get("body") or ""):
            tracked.setdefault((int(src), tgt), f"conflict-issue #{issue['number']}")

    gaps: list[dict[str, Any]] = []
    for pr in merged_prs:
        base = pr.get("baseRefName", "")
        if base not in active_branches:
            continue
        if not pr_requires_parity(pr, req_types, req_prefixes):
            continue
        labels = {lbl.get("name", "") for lbl in pr.get("labels", [])}
        expected_targets = expected_targets_for_pr(
            base=base,
            labels=labels,
            active_branches=active_branches,
            port_label_to_branch=port_label_to_branch,
            is_maintenance=pr_is_maintenance(pr, req_types),
            feature_frozen_branches=feature_frozen_branches,
        )
        if not expected_targets:
            continue

        num = int(pr["number"])
        merge_oid = (pr.get("mergeCommit") or {}).get("oid", "")
        commit_oids = {
            c.get("oid", "") for c in pr.get("commits", []) if c.get("oid")
        }
        if merge_oid:
            commit_oids.add(merge_oid)
        short_oids = {oid[:7] for oid in commit_oids if len(oid) >= 7}

        missing_targets: list[str] = []
        for target in expected_targets:
            if (num, target) in tracked:
                continue
            if ancestor_checker and merge_oid and ancestor_checker(merge_oid, target):
                continue
            cp_set = cherry_picks_by_branch.get(target, set())
            if (commit_oids & cp_set) or (short_oids & cp_set):
                continue
            missing_targets.append(target)

        if missing_targets:
            gaps.append(
                {
                    "pr_number": num,
                    "base": base,
                    "title": pr.get("title", ""),
                    "url": pr.get("url", ""),
                    "merged_at": pr.get("mergedAt", ""),
                    "missing_targets": missing_targets,
                }
            )
    return gaps


def analyze_lockfile_parity(
    active_branches: list[str],
    *,
    skip_network: bool = False,
) -> dict[str, Any]:
    crates_by_branch: dict[str, dict[str, set[str]]] = {}
    all_pairs: set[tuple[str, str]] = set()
    for branch in active_branches:
        lock_text = run_cmd(["git", "show", f"origin/{branch}:Cargo.lock"], check=False)
        crates = parse_cargo_lock_crates(lock_text)
        crates_by_branch[branch] = crates
        for name, versions in crates.items():
            for ver in versions:
                all_pairs.add((name, ver))

    osv_map: dict[tuple[str, str], list[str]] = {}
    osv_error: str | None = None
    if not skip_network and all_pairs:
        try:
            osv_map = query_osv_batch(sorted(all_pairs))
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            osv_error = str(exc)

    cves_by_branch: dict[str, list[dict[str, Any]]] = {}
    for branch, crates in crates_by_branch.items():
        findings: list[dict[str, Any]] = []
        for name, versions in sorted(crates.items()):
            for ver in sorted(versions):
                vulns = osv_map.get((name, ver), [])
                if vulns:
                    findings.append({"crate": name, "version": ver, "ids": vulns})
        cves_by_branch[branch] = findings

    # Find crates with differing resolved versions across active branches
    all_names = sorted({n for c in crates_by_branch.values() for n in c})
    skewed: list[dict[str, Any]] = []
    for name in all_names:
        per_branch = {
            b: sorted(crates_by_branch[b].get(name, set())) for b in active_branches
        }
        distinct = {tuple(v) for v in per_branch.values()}
        if len(distinct) > 1:
            skewed.append({"crate": name, "versions": per_branch})

    return {
        "osv_error": osv_error,
        "cves_by_branch": cves_by_branch,
        "skewed_crate_count": len(skewed),
        "skewed_sample": skewed[:25],
    }


def analyze_release_ledger_parity(
    *,
    main_changelog_text: str,
    releases: list[dict[str, Any]],
) -> dict[str, Any]:
    """Audit that every published v* GitHub Release (>= v1.0.0) is in main:CHANGELOG.md
    and carries real release notes rather than the legacy 1-line boilerplate stub."""
    import importlib.util

    ext_path = pathlib.Path(__file__).resolve().with_name("extract-release-notes.py")
    spec = importlib.util.spec_from_file_location("extract_release_notes", str(ext_path))
    assert spec and spec.loader
    ext = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ext)

    main_versions = {
        s["version"]
        for s in ext.parse_changelog_sections(main_changelog_text)
        if s["version"].lower() != "unreleased"
    }
    min_key = ext.semver_sort_key("1.0.0")
    missing_in_changelog: list[str] = []
    boilerplate_releases: list[str] = []
    checked_count = 0

    for rel in releases:
        if rel.get("draft") or rel.get("prerelease"):
            continue
        tag = str(rel.get("tag_name") or rel.get("tagName") or "").strip()
        if not tag.startswith("v"):
            continue
        ver = tag[1:]
        if not ext.SEMVER_RE.match(ver) or ext.semver_sort_key(ver) < min_key:
            continue
        checked_count += 1
        if ver not in main_versions:
            missing_in_changelog.append(tag)
        body = str(rel.get("body") or "")
        if ext.is_boilerplate_release_notes(body):
            boilerplate_releases.append(tag)

    return {
        "checked_releases": checked_count,
        "missing_in_main_changelog": sorted(missing_in_changelog),
        "boilerplate_release_notes": sorted(boilerplate_releases),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Cross-branch patch and CVE parity auditor")
    parser.add_argument("--manifest", default=str(DEFAULT_MANIFEST))
    parser.add_argument("--repo", default=None)
    parser.add_argument("--days", type=int, default=30, help="Lookback window in days")
    parser.add_argument("--no-fetch", action="store_true")
    parser.add_argument("--skip-network", action="store_true", help="Skip live OSV.dev queries")
    parser.add_argument("--out-json", default=None)
    parser.add_argument("--out-md", default=None)
    parser.add_argument("--fail-on-cve", action="store_true")
    parser.add_argument("--fail-on-unported", action="store_true")
    parser.add_argument("--fail-on-changelog-drift", action="store_true")
    args = parser.parse_args()

    manifest = load_manifest(args.manifest)
    repo_flags = ["-R", args.repo] if args.repo else []
    active_line_objs = [
        line for line in manifest.get("lines", []) if line.get("status") != "eol"
    ]
    active_branches = [line["branch"] for line in active_line_objs]
    feature_frozen_branches = {
        line["branch"] for line in active_line_objs if line.get("feature_freeze", False)
    }
    port_label_to_branch = {
        line["port_label"]: line["branch"]
        for line in active_line_objs
        if line.get("port_label")
    }
    gov = manifest.get("governance", {})
    req_types = set(gov.get("port_required_commit_types", ["fix", "security", "revert"]))
    req_prefixes = tuple(
        gov.get(
            "port_required_path_prefixes",
            ["crates/", "Cargo.toml", "Cargo.lock", "SECURITY.md"],
        )
    )

    if not args.no_fetch:
        for branch in active_branches:
            run_cmd(
                ["git", "fetch", "origin", f"+refs/heads/{branch}:refs/remotes/origin/{branch}"],
                check=False,
            )

    cutoff = dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=args.days)
    raw_merged = gh_json(
        [
            "pr",
            "list",
            *repo_flags,
            "--state",
            "merged",
            "--limit",
            "60",
            "--json",
            "number,baseRefName,title,body,labels,mergedAt,mergeCommit,files,url",
        ]
    )
    merged_prs = []
    for pr in raw_merged:
        ts = pr.get("mergedAt")
        if ts:
            dt_val = dt.datetime.fromisoformat(ts.replace("Z", "+00:00"))
            if dt_val < cutoff:
                continue
        merge_oid = (pr.get("mergeCommit") or {}).get("oid", "")
        local_commits: list[dict[str, str]] = []
        if merge_oid:
            out = run_cmd(
                ["git", "rev-list", f"{merge_oid}^1..{merge_oid}^2"], check=False
            ).strip()
            for sha in out.splitlines():
                if sha.strip():
                    local_commits.append({"oid": sha.strip()})
        pr["commits"] = local_commits
        merged_prs.append(pr)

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
            "number,baseRefName,body,labels",
        ]
    )
    conflict_issues = gh_json(
        [
            "issue",
            "list",
            *repo_flags,
            "--state",
            "open",
            "--label",
            "port-conflict",
            "--limit",
            "100",
            "--json",
            "number,body",
        ]
    )

    cherry_picks = {b: collect_cherry_picked_shas(b, args.days) for b in active_branches}
    gaps = analyze_pr_parity(
        active_branches=active_branches,
        merged_prs=merged_prs,
        open_prs=open_prs,
        conflict_issues=conflict_issues,
        cherry_picks_by_branch=cherry_picks,
        req_types=req_types,
        req_prefixes=req_prefixes,
        ancestor_checker=is_ancestor,
        port_label_to_branch=port_label_to_branch,
        feature_frozen_branches=feature_frozen_branches,
    )
    lock_audit = analyze_lockfile_parity(active_branches, skip_network=args.skip_network)

    # Audit unified main:CHANGELOG.md and published GitHub Release notes
    canonical_branch = (
        (manifest.get("release_policy") or {}).get("canonical_changelog_branch")
        or manifest.get("control_plane_branch")
        or "main"
    )
    main_cl_text = run_cmd(["git", "show", f"origin/{canonical_branch}:CHANGELOG.md"], check=False)
    if not main_cl_text and (REPO_ROOT / "CHANGELOG.md").is_file():
        main_cl_text = (REPO_ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    repo_slug = args.repo or "modootoday/arks"
    raw_releases: list[dict[str, Any]] = []
    if not args.skip_network:
        try:
            raw_releases = gh_json(["api", f"repos/{repo_slug}/releases?per_page=50"])
        except RuntimeError:
            raw_releases = []
    ledger_audit = analyze_release_ledger_parity(
        main_changelog_text=main_cl_text,
        releases=raw_releases,
    )

    total_cves = sum(len(v) for v in lock_audit["cves_by_branch"].values())
    changelog_drift_count = len(ledger_audit["missing_in_main_changelog"]) + len(
        ledger_audit["boilerplate_release_notes"]
    )
    report = {
        "generated_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "active_branches": active_branches,
        "lookback_days": args.days,
        "unported_pr_count": len(gaps),
        "unported_prs": gaps,
        "total_branch_cve_findings": total_cves,
        "lockfile_parity": lock_audit,
        "release_ledger_parity": ledger_audit,
    }

    md_lines = [
        "# Cross-Branch Patch, CVE & Release-Ledger Parity Audit",
        "",
        f"- **Active release lines:** {', '.join(f'`{b}`' for b in active_branches)}",
        f"- **Lookback window:** last `{args.days}` days",
        f"- **Unported/unwaived fix/code PRs:** `{len(gaps)}`",
        f"- **Total branch OSV CVE findings:** `{total_cves}`"
        + (" *(OSV skipped)*" if args.skip_network else ""),
        f"- **Cargo.lock version-skewed crates:** `{lock_audit['skewed_crate_count']}`",
        f"- **Published releases checked (`>= v1.0.0`):** `{ledger_audit['checked_releases']}` "
        f"(missing in `{canonical_branch}:CHANGELOG.md`: `{len(ledger_audit['missing_in_main_changelog'])}`, "
        f"boilerplate release notes: `{len(ledger_audit['boilerplate_release_notes'])}`)",
        "",
        "## Per-Branch Cargo.lock OSV Security Status",
        "",
        "| Branch | OSV CVE Findings | Details |",
        "|---|---:|---|",
    ]
    for b in active_branches:
        findings = lock_audit["cves_by_branch"].get(b, [])
        if findings:
            det = ", ".join(
                f"`{f['crate']} {f['version']}` ({'/'.join(f['ids'])})" for f in findings
            )
        else:
            det = "Clean (0 CVEs)" if not args.skip_network else "OSV skipped"
        md_lines.append(f"| `{b}` | **{len(findings)}** | {det} |")

    md_lines.extend(["", "## Release Ledger & Notes Parity", ""])
    if changelog_drift_count:
        if ledger_audit["missing_in_main_changelog"]:
            miss_tags = ", ".join(f"`{t}`" for t in ledger_audit["missing_in_main_changelog"])
            md_lines.append(f"- Missing from `{canonical_branch}:CHANGELOG.md`: {miss_tags}")
        if ledger_audit["boilerplate_release_notes"]:
            bp_tags = ", ".join(f"`{t}`" for t in ledger_audit["boilerplate_release_notes"])
            md_lines.append(f"- Boilerplate GitHub Release notes detected: {bp_tags}")
    else:
        md_lines.append(
            f"All checked published releases are recorded in `{canonical_branch}:CHANGELOG.md` "
            "and have non-boilerplate GitHub Release notes."
        )

    md_lines.extend(["", "## Unported / Unwaived Recent PRs", ""])
    if gaps:
        md_lines.extend(
            [
                "| PR | Base | Missing Target(s) | Title |",
                "|---|---|---|---|",
            ]
        )
        for g in gaps[:40]:
            miss = ", ".join(f"`{t}`" for t in g["missing_targets"])
            md_lines.append(
                f"| [#{g['pr_number']}]({g['url']}) | `{g['base']}` | {miss} | {g['title']} |"
            )
    else:
        md_lines.append("All inspected fix/code PRs are ported, waived (`port/none`), or tracked.")

    md = "\n".join(md_lines) + "\n"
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
            fh.write(md)

    if args.fail_on_cve and total_cves > 0:
        return 1
    if args.fail_on_unported and gaps:
        return 1
    if args.fail_on_changelog_drift and changelog_drift_count > 0:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
