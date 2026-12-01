#!/usr/bin/env python3
"""Centralized multi-line release-line registry, port-policy gate, auto-port bot,
and Matrix Upstream Tech Radar aggregator for modootoday/arks.

Stdlib-only Python 3 maintainer control-plane script (zero external secrets;
never invoked by product crates).

Subcommands:
  matrix        Emit GitHub Actions matrix JSON from .github/release-lines.json.
  policy-check  Enforce port/* label and Port-Waiver policy on pull requests.
  auto-port     Cherry-pick linear topic commits from a merged PR to target lines,
                opening compliant port PRs or port-conflict issues.
  triage-radar  Aggregate multi-branch upstream-tech-radar.json reports and
                optionally manage a central security-tracking GitHub issue.

Cite: .spec/sot/multi-line-maintenance-and-session-topology.sot.md
      .spec/adr/20261130113500-centralized-multi-line-maintenance-and-4-session-topology.adr.md
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import subprocess
import sys
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = REPO_ROOT / ".github" / "release-lines.json"
OWNER_NAME = "Choi Won"
OWNER_EMAIL = "1237913+myso-kr@users.noreply.github.com"

COMMIT_TYPE_RE = re.compile(r"^([a-z]+)(?:\([^)]*\))?!?:")
PORT_WAIVER_RE = re.compile(
    r"^\s*(?:-\s*)?(?:\*\*)?Port-Waiver:(?:\*\*)?\s*(.+?)\s*$",
    re.IGNORECASE | re.MULTILINE,
)
PLACEHOLDER_WAIVERS = {
    "",
    "n/a",
    "na",
    "none",
    "tbd",
    "todo",
    "<required only when labeled port/none; remove or leave n/a when porting>",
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


def run_cmd(
    cmd: list[str],
    *,
    cwd: pathlib.Path | None = None,
    env: dict[str, str] | None = None,
    check: bool = True,
) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        cmd,
        cwd=str(cwd or REPO_ROOT),
        env=env,
        text=True,
        capture_output=True,
    )
    if check and proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"stdout: {proc.stdout.strip()}\nstderr: {proc.stderr.strip()}"
        )
    return proc


def gh_json(args: list[str]) -> Any:
    return json.loads(run_cmd(["gh", *args]).stdout)


def load_manifest(path: pathlib.Path | str | None = None) -> dict[str, Any]:
    manifest_path = pathlib.Path(path) if path else DEFAULT_MANIFEST
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(data, dict) or not isinstance(data.get("lines"), list):
        raise ValueError(f"invalid release-lines manifest: {manifest_path}")
    return data


def active_lines(manifest: dict[str, Any]) -> list[dict[str, Any]]:
    return [line for line in manifest.get("lines", []) if line.get("status") != "eol"]


def sanitize_slug(value: str) -> str:
    slug = re.sub(r"[^a-z0-9]+", "-", value.lower()).strip("-")
    return slug or "line"


def build_port_branch(pr_number: int, target_id: str) -> str:
    slug = f"port-{pr_number}-to-{sanitize_slug(target_id)}"
    return f"agy/fix/{slug[:48].rstrip('-')}"


def extract_port_waiver(body: str) -> str | None:
    match = PORT_WAIVER_RE.search(body or "")
    if not match:
        return None
    raw = match.group(1).strip().strip("`").strip()
    if raw.lower() in PLACEHOLDER_WAIVERS:
        return None
    if raw.startswith("<") and raw.endswith(">"):
        return None
    return raw


def subject_matches_types(subject: str, commit_types: set[str]) -> bool:
    m = COMMIT_TYPE_RE.match((subject or "").strip())
    return bool(m and m.group(1) in commit_types)


def path_matches_prefixes(path: str, prefixes: tuple[str, ...]) -> bool:
    for prefix in prefixes:
        if prefix.endswith("/"):
            if path.startswith(prefix):
                return True
        elif path == prefix:
            return True
    return False


def is_maintenance_pr(
    manifest: dict[str, Any],
    *,
    title: str,
    commit_subjects: list[str] | None = None,
    files: list[str] | None = None,
) -> bool:
    """Return True when a PR qualifies for feature-frozen GA maintenance lines."""
    gov = manifest.get("governance", {})
    req_types = set(gov.get("port_required_commit_types", ["fix", "security", "revert"]))
    if subject_matches_types(title, req_types):
        return True
    for subj in commit_subjects or []:
        if subject_matches_types(subj, req_types):
            return True
    for path in files or []:
        if path == "SECURITY.md":
            return True
    return False


def resolve_port_targets(
    manifest: dict[str, Any],
    *,
    base_branch: str,
    labels: list[str],
    explicit_targets: list[str] | None = None,
    allow_feature_frozen: bool = True,
) -> list[dict[str, Any]]:
    lines = active_lines(manifest)
    by_branch = {line["branch"]: line for line in lines}
    by_id = {line["id"]: line for line in lines}
    by_label = {line.get("port_label"): line for line in lines if line.get("port_label")}

    selected: dict[str, dict[str, Any]] = {}

    if explicit_targets:
        for raw in explicit_targets:
            key = raw.strip()
            if not key:
                continue
            line = by_branch.get(key) or by_id.get(key)
            if not line:
                raise ValueError(f"unknown or EOL target line '{key}'")
            if line["branch"] != base_branch:
                selected[line["branch"]] = line
        return list(selected.values())

    label_set = set(labels)
    if "port/all-active" in label_set:
        for line in lines:
            if not line.get("auto_port_on_all_active") or line["branch"] == base_branch:
                continue
            if line.get("feature_freeze", False) and not allow_feature_frozen:
                continue
            selected[line["branch"]] = line

    for lbl in labels:
        line = by_label.get(lbl)
        if line and line["branch"] != base_branch:
            selected[line["branch"]] = line

    return list(selected.values())


def evaluate_port_policy(
    manifest: dict[str, Any],
    *,
    base_branch: str,
    title: str,
    body: str,
    labels: list[str],
    files: list[str],
    commit_subjects: list[str],
) -> tuple[bool, bool, list[str], list[str]]:
    """Return (ok, required, target_branches, messages)."""
    gov = manifest.get("governance", {})
    req_types = set(gov.get("port_required_commit_types", ["fix", "security", "revert"]))
    req_prefixes = tuple(
        gov.get(
            "port_required_path_prefixes",
            ["crates/", "Cargo.toml", "Cargo.lock", "SECURITY.md"],
        )
    )
    lines = active_lines(manifest)
    active_branches = {line["branch"] for line in lines}
    valid_port_labels = {
        line["port_label"] for line in lines if line.get("port_label")
    } | {"port/all-active", "port/none"}

    label_set = set(labels)
    messages: list[str] = []

    if base_branch not in active_branches:
        messages.append(
            f"Base branch '{base_branch}' is not an active managed line; policy skipped."
        )
        return True, False, [], messages

    if "auto-port" in label_set:
        messages.append("PR carries 'auto-port' label (automated port PR); recursion guard active.")
        return True, False, [], messages

    present_port_labels = sorted(lbl for lbl in label_set if lbl in valid_port_labels)
    target_port_labels = [lbl for lbl in present_port_labels if lbl != "port/none"]

    if "port/none" in label_set and target_port_labels:
        messages.append(
            f"Contradictory port labels: 'port/none' cannot be combined with {target_port_labels}."
        )
        return False, True, [], messages

    maint_pr = is_maintenance_pr(
        manifest, title=title, commit_subjects=commit_subjects, files=files
    )
    resolved = resolve_port_targets(
        manifest,
        base_branch=base_branch,
        labels=labels,
        allow_feature_frozen=maint_pr,
    )
    resolved_branches = [line["branch"] for line in resolved]

    if target_port_labels and not resolved_branches:
        messages.append(
            f"Port label(s) {target_port_labels} match no eligible target line from base '{base_branch}'."
        )
        return False, True, [], messages

    triggers: list[str] = []
    if subject_matches_types(title, req_types):
        triggers.append(f"PR title '{title}'")
    for subj in commit_subjects:
        if subject_matches_types(subj, req_types):
            triggers.append(f"commit '{subj}'")
            break
    matched_paths = [f for f in files if path_matches_prefixes(f, req_prefixes)]
    if matched_paths:
        triggers.append(f"paths ({', '.join(matched_paths[:3])})")

    required = bool(triggers)

    if not required and not present_port_labels:
        messages.append("Non-code / non-fix PR without port labels: port declaration optional.")
        return True, False, [], messages

    if required and not present_port_labels:
        allowed = sorted(valid_port_labels)
        messages.append(
            "Missing required port-intent label for cross-line governance "
            f"(triggered by: {'; '.join(triggers)})."
        )
        messages.append(
            f"Add one of: {', '.join(allowed)} (if 'port/none', include 'Port-Waiver: <reason>' in PR body)."
        )
        return False, True, [], messages

    if "port/none" in label_set:
        waiver = extract_port_waiver(body)
        if not waiver and "dependencies" not in label_set:
            messages.append(
                "Label 'port/none' requires a non-empty 'Port-Waiver: <reason>' line in the PR body."
            )
            return False, required, [], messages
        reason = waiver or "Dependabot per-branch dependency update"
        messages.append(f"Single-branch scope explicitly waived via 'port/none' ({reason}).")
        return True, required, [], messages

    messages.append(
        f"Port intent declared ({', '.join(target_port_labels)}) -> targets: {', '.join(resolved_branches)}."
    )
    return True, required, resolved_branches, messages


def cmd_matrix(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    lines = manifest.get("lines", [])
    include: list[dict[str, Any]] = []
    for line in lines:
        status = line.get("status", "active")
        if args.filter == "cve_scan":
            if status == "eol" or not line.get("cve_scan", False):
                continue
        elif args.filter == "active":
            if status == "eol":
                continue
        include.append(
            {
                "id": line["id"],
                "branch": line["branch"],
                "series": line.get("series", ""),
                "role": line.get("role", ""),
                "msrv_check": bool(line.get("msrv_check", True)),
            }
        )
    payload = json.dumps({"include": include}, separators=(",", ":"))
    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as fh:
            fh.write(f"matrix={payload}\n")
    print(payload)
    return 0


def cmd_policy_check(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    repo_flags = ["-R", args.repo] if args.repo else []

    if args.pr_number is not None:
        pr = gh_json(
            [
                "pr",
                "view",
                str(args.pr_number),
                *repo_flags,
                "--json",
                "baseRefName,title,body,labels,files,commits",
            ]
        )
        base_branch = pr.get("baseRefName", "")
        title = pr.get("title", "")
        body = pr.get("body", "")
        labels = [lbl.get("name", "") for lbl in pr.get("labels", [])]
        files = [f.get("path", "") for f in pr.get("files", [])]
        subjects = [c.get("messageHeadline", "") for c in pr.get("commits", [])]
    else:
        base_branch = args.base or ""
        title = args.title or ""
        body = args.body or ""
        labels = [x.strip() for x in (args.labels or "").split(",") if x.strip()]
        files = args.files or []
        subjects = args.subjects or []

    ok, required, targets, messages = evaluate_port_policy(
        manifest,
        base_branch=base_branch,
        title=title,
        body=body,
        labels=labels,
        files=files,
        commit_subjects=subjects,
    )

    status_word = "PASS" if ok else "FAIL"
    summary_lines = [
        f"## Multi-Line Port Policy — **{status_word}**",
        "",
        f"- **Base branch:** `{base_branch}`",
        f"- **Policy required:** `{required}`",
        f"- **Labels:** `{', '.join(labels) if labels else 'none'}`",
        f"- **Resolved auto-port targets:** `{', '.join(targets) if targets else 'none'}`",
        "",
    ]
    for msg in messages:
        summary_lines.append(f"- {msg}")
    summary = "\n".join(summary_lines) + "\n"
    print(summary)

    summary_file = args.summary_file or os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_file:
        with open(summary_file, "a", encoding="utf-8") as fh:
            fh.write(summary)

    return 0 if ok else 1


def extract_topic_commits(merge_oid: str) -> list[str]:
    parent_check = run_cmd(
        ["git", "rev-parse", "--verify", "--quiet", f"{merge_oid}^2"], check=False
    )
    if parent_check.returncode == 0:
        out = run_cmd(["git", "rev-list", "--reverse", f"{merge_oid}^1..{merge_oid}^2"]).stdout
        commits = [line.strip() for line in out.splitlines() if line.strip()]
        if commits:
            return commits
    return [merge_oid]


def create_or_update_conflict_issue(
    *,
    repo_flags: list[str],
    pr_number: int,
    pr_url: str,
    base_branch: str,
    target_branch: str,
    failing_sha: str,
    conflicted_files: list[str],
    stderr_snippet: str,
) -> str:
    marker = f"<!-- arks:port-conflict:pr-{pr_number}:to-{target_branch} -->"
    title = f"[Port Conflict] PR #{pr_number} ({base_branch} -> {target_branch})"
    existing = gh_json(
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
            "number,body,url",
        ]
    )
    port_branch = build_port_branch(pr_number, target_branch)
    files_md = (
        "\n".join(f"- `{f}`" for f in conflicted_files)
        if conflicted_files
        else "- *(see stderr below)*"
    )
    body = (
        f"{marker}\n"
        f"Automated cherry-pick of PR #{pr_number} ({pr_url}) from `{base_branch}` into "
        f"`{target_branch}` encountered merge conflicts.\n\n"
        f"### Conflict Details\n"
        f"- **Source PR:** #{pr_number} ({pr_url})\n"
        f"- **Source Branch:** `{base_branch}`\n"
        f"- **Target Branch:** `{target_branch}`\n"
        f"- **Failing Commit:** `{failing_sha}`\n\n"
        f"### Conflicted Files\n{files_md}\n\n"
        f"### Manual Resolution (`S-sec` / target-line session)\n"
        f"```bash\n"
        f"git fetch origin {target_branch} {base_branch}\n"
        f"git checkout -b {port_branch} origin/{target_branch}\n"
        f"git cherry-pick -x {failing_sha}\n"
        f"# Resolve conflicts, commit with owner noreply identity, run gate, and open PR --base {target_branch}\n"
        f"```\n\n"
        f"Include `Ports #{pr_number}` and `Port-Waiver: Manual port of #{pr_number}` in the PR body.\n\n"
        f"<details><summary>git cherry-pick output</summary>\n\n```\n{stderr_snippet[:1500]}\n```\n</details>\n"
    )

    for issue in existing:
        if marker in (issue.get("body") or ""):
            run_cmd(
                [
                    "gh",
                    "issue",
                    "edit",
                    str(issue["number"]),
                    *repo_flags,
                    "--body",
                    body,
                ]
            )
            return issue.get("url", f"#{issue['number']}")

    out = run_cmd(
        [
            "gh",
            "issue",
            "create",
            *repo_flags,
            "--title",
            title,
            "--label",
            "port-conflict",
            "--label",
            "needs-human",
            "--body",
            body,
        ]
    ).stdout.strip()
    return out


def cmd_auto_port(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    repo_flags = ["-R", args.repo] if args.repo else []

    pr = gh_json(
        [
            "pr",
            "view",
            str(args.pr_number),
            *repo_flags,
            "--json",
            "number,baseRefName,headRefName,title,body,labels,mergeCommit,mergedAt,url,files",
        ]
    )
    if not pr.get("mergedAt") or not pr.get("mergeCommit"):
        print(f"PR #{args.pr_number} is not merged; skipping auto-port.")
        return 0

    base_branch = pr["baseRefName"]
    labels = [lbl.get("name", "") for lbl in pr.get("labels", [])]
    explicit_targets = (
        [t.strip() for t in args.targets.split(",") if t.strip()]
        if args.targets
        else None
    )

    if "auto-port" in labels and not explicit_targets:
        print(f"PR #{args.pr_number} carries 'auto-port'; skipping to prevent recursion.")
        return 0

    pr_files = [f.get("path", "") for f in pr.get("files", [])]
    maint_pr = is_maintenance_pr(
        manifest,
        title=pr.get("title", ""),
        files=pr_files,
    )
    targets = resolve_port_targets(
        manifest,
        base_branch=base_branch,
        labels=labels,
        explicit_targets=explicit_targets,
        allow_feature_frozen=maint_pr,
    )
    if "port/all-active" in set(labels) and not explicit_targets and not maint_pr:
        skipped_frozen = [
            line["branch"]
            for line in active_lines(manifest)
            if line.get("auto_port_on_all_active")
            and line.get("feature_freeze", False)
            and line["branch"] != base_branch
            and line["branch"] not in {t["branch"] for t in targets}
        ]
        if skipped_frozen:
            print(
                f"PR #{args.pr_number} ({pr.get('title', '')}) is non-maintenance; "
                f"skipping feature_freeze line(s): {', '.join(skipped_frozen)}."
            )
    if not targets:
        print(f"PR #{args.pr_number} has no target release lines to port.")
        return 0

    merge_oid = pr["mergeCommit"]["oid"]
    run_cmd(["git", "fetch", "origin", f"+refs/heads/{base_branch}:refs/remotes/origin/{base_branch}"])
    run_cmd(["git", "fetch", "origin", merge_oid], check=False)
    commits = extract_topic_commits(merge_oid)
    print(
        f"PR #{args.pr_number} ({base_branch}) commits to port ({len(commits)}): "
        f"{', '.join(c[:8] for c in commits)}"
    )

    git_env = os.environ.copy()
    git_env["GIT_AUTHOR_NAME"] = OWNER_NAME
    git_env["GIT_AUTHOR_EMAIL"] = OWNER_EMAIL
    git_env["GIT_COMMITTER_NAME"] = OWNER_NAME
    git_env["GIT_COMMITTER_EMAIL"] = OWNER_EMAIL

    summary_rows: list[str] = []
    any_conflict = False
    has_custom_token = os.environ.get("ARKS_PORT_BOT_CUSTOM_TOKEN", "false") == "true"

    for line in targets:
        target_branch = line["branch"]
        port_branch = build_port_branch(args.pr_number, line["id"])
        print(f"\n--- Porting PR #{args.pr_number} -> {target_branch} ({port_branch}) ---")

        existing_prs = gh_json(
            [
                "pr",
                "list",
                *repo_flags,
                "--state",
                "open",
                "--head",
                port_branch,
                "--base",
                target_branch,
                "--json",
                "number,url",
            ]
        )
        if existing_prs:
            url = existing_prs[0]["url"]
            print(f"Open port PR already exists: {url}")
            summary_rows.append(f"| `{target_branch}` | Existing PR | {url} |")
            continue

        run_cmd(["git", "fetch", "origin", f"+refs/heads/{target_branch}:refs/remotes/origin/{target_branch}"])
        base_tip = run_cmd(["git", "rev-parse", "--short", f"origin/{target_branch}"]).stdout.strip()
        run_cmd(["git", "checkout", "-B", port_branch, f"origin/{target_branch}"])

        conflict_sha: str | None = None
        conflict_files: list[str] = []
        conflict_err = ""

        for sha in commits:
            cp = run_cmd(["git", "cherry-pick", "-x", sha], env=git_env, check=False)
            if cp.returncode != 0:
                conflict_sha = sha
                u_out = run_cmd(
                    ["git", "diff", "--name-only", "--diff-filter=U"], check=False
                ).stdout
                conflict_files = [f.strip() for f in u_out.splitlines() if f.strip()]
                conflict_err = (cp.stderr or cp.stdout or "").strip()
                run_cmd(["git", "cherry-pick", "--abort"], check=False)
                break

        if conflict_sha:
            any_conflict = True
            print(f"CONFLICT on {target_branch} at {conflict_sha[:8]}: {conflict_files}")
            if args.dry_run:
                summary_rows.append(
                    f"| `{target_branch}` | Conflict (dry-run) | `{conflict_sha[:8]}` |"
                )
            else:
                issue_ref = create_or_update_conflict_issue(
                    repo_flags=repo_flags,
                    pr_number=args.pr_number,
                    pr_url=pr["url"],
                    base_branch=base_branch,
                    target_branch=target_branch,
                    failing_sha=conflict_sha,
                    conflicted_files=conflict_files,
                    stderr_snippet=conflict_err,
                )
                summary_rows.append(
                    f"| `{target_branch}` | Conflict -> Issue | {issue_ref} |"
                )
            continue

        changed = run_cmd(
            ["git", "diff", "--name-only", f"origin/{target_branch}..HEAD"]
        ).stdout.splitlines()
        touched_hot = sorted(f for f in changed if f in HOT_FILES)
        hot_str = ", ".join(touched_hot) if touched_hot else "none"

        short_title = pr["title"]
        if len(short_title) > 52:
            short_title = short_title[:49].rstrip() + "..."
        pr_title = f"fix(port): [{target_branch}] port #{args.pr_number} ({short_title})"

        auto_merge_enabled = has_custom_token and not getattr(args, "no_auto_merge", False)
        ci_note = (
            "Opened with dedicated port token; CI workflows trigger automatically and "
            "native auto-merge is enabled once all required checks pass."
            if auto_merge_enabled
            else (
                "Opened with dedicated port token; CI workflows trigger automatically "
                "(auto-merge disabled by workflow input)."
                if has_custom_token
                else (
                    "Opened with default `GITHUB_TOKEN`: GitHub Actions does not auto-trigger "
                    "`on: pull_request` workflows on token-created PRs. Close and reopen this PR "
                    "(or trigger a branch update from `S-sec`) so required CI checks run before merge."
                )
            )
        )
        pr_body = (
            f"## Summary\n\n"
            f"- Automated cherry-pick port of PR #{args.pr_number} ({pr['url']}) "
            f"from `{base_branch}` onto `{target_branch}`.\n"
            f"- Ports #{args.pr_number}\n"
            f"- Source commits: {', '.join(f'`{c[:8]}`' for c in commits)}\n\n"
            f"## Parallel Lease\n\n"
            f"- **Runtime:** agy\n"
            f"- **Tier:** Tier B (Automated cross-line port)\n"
            f"- **Lane:** L-security\n"
            f"- **Hot files touched:** {hot_str}\n"
            f"- **Base tip:** `{base_tip}`\n"
            f"- **Port-Waiver:** Automated cross-line port of #{args.pr_number}\n\n"
            f"## Verification\n\n"
            f"- Clean `git cherry-pick -x` against `origin/{target_branch}` (`{base_tip}`).\n"
            f"- {ci_note}\n\n"
            f"## Class\n\n"
            f"- **Level:** A1 — automated cross-branch port PR (`needs-human` attached for CI & review verification).\n\n"
            f"---\n"
            f"Prepared with agy multi-line control plane.\n"
        )

        if args.dry_run:
            print(f"[DRY-RUN] Would push {port_branch} and open PR against {target_branch}: {pr_title}")
            summary_rows.append(f"| `{target_branch}` | Clean (dry-run) | `{port_branch}` |")
            continue

        run_cmd(["git", "push", "-u", "origin", port_branch])
        pr_url = run_cmd(
            [
                "gh",
                "pr",
                "create",
                *repo_flags,
                "--base",
                target_branch,
                "--head",
                port_branch,
                "--title",
                pr_title,
                "--label",
                "auto-port",
                "--label",
                "port/none",
                "--label",
                "needs-human",
                "--body",
                pr_body,
            ]
        ).stdout.strip()
        print(f"Opened port PR: {pr_url}")
        outcome_label = "Opened PR"
        if auto_merge_enabled:
            merge_proc = run_cmd(
                ["gh", "pr", "merge", pr_url, *repo_flags, "--auto", "--merge"],
                check=False,
            )
            if merge_proc.returncode == 0:
                print(f"Enabled native auto-merge on {pr_url}")
                outcome_label = "Opened PR (auto-merge)"
            else:
                print(
                    f"Warning: could not enable auto-merge on {pr_url}: "
                    f"{(merge_proc.stderr or merge_proc.stdout).strip()}",
                    file=sys.stderr,
                )
        summary_rows.append(f"| `{target_branch}` | {outcome_label} | {pr_url} |")

    summary_file = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_file and summary_rows:
        md = (
            f"## Auto-Port Summary for PR #{args.pr_number}\n\n"
            f"| Target Branch | Outcome | Link |\n"
            f"|---|---|---|\n"
            + "\n".join(summary_rows)
            + "\n"
        )
        with open(summary_file, "a", encoding="utf-8") as fh:
            fh.write(md)

    if any_conflict and args.fail_on_conflict:
        return 2
    return 0


def cmd_triage_radar(args: argparse.Namespace) -> int:
    artifacts_dir = pathlib.Path(args.artifacts_dir)
    repo_flags = ["-R", args.repo] if args.repo else []
    reports: list[tuple[str, dict[str, Any]]] = []

    for json_path in sorted(artifacts_dir.rglob("upstream-tech-radar.json")):
        data = json.loads(json_path.read_text(encoding="utf-8"))
        line_name = json_path.parent.name.removeprefix("upstream-tech-radar-")
        reports.append((line_name, data))

    if not reports:
        print(f"No upstream-tech-radar.json files found under {artifacts_dir}", file=sys.stderr)
        return 1

    rows: list[str] = []
    vulnerable_lines: list[tuple[str, list[dict[str, Any]]]] = []
    untracked_failures: list[str] = []

    for line_name, data in reports:
        osv = data.get("osv", {})
        cve_count = int(osv.get("cve_count", 0))
        vulns = osv.get("vulnerabilities", [])
        msrv = data.get("msrv_drift", {})
        eff_msrv = msrv.get("locked_effective_msrv", "unknown")
        decl_msrv = msrv.get("declared_msrv", "unknown")
        inv = data.get("inventory", {})
        untracked = int(inv.get("untracked_total", 0))
        status = "FAIL (CVE)" if cve_count > 0 else ("WARN (untracked)" if untracked > 0 else "PASS")
        rows.append(
            f"| `{line_name}` | **{cve_count}** | `{eff_msrv}` (decl `{decl_msrv}`) | `{untracked}` | {status} |"
        )
        if cve_count > 0:
            vulnerable_lines.append((line_name, vulns))
        if untracked > 0:
            untracked_failures.append(line_name)

    md_lines = [
        "# Multi-Branch Upstream Tech Radar — Central Summary",
        "",
        "> Telemetry only: proves live OSV CVE-0 / locked MSRV / inventory continuity per branch; "
        "never replaces Docker clean-room receipts.",
        "",
        "| Release Line | OSV CVEs | Effective MSRV | Untracked Cmds | Status |",
        "|---|---:|---|---:|---|",
        *rows,
        "",
    ]
    if vulnerable_lines:
        md_lines.append("## Active OSV Vulnerabilities Across Lines")
        md_lines.append("")
        for line_name, vulns in vulnerable_lines:
            ids = sorted({str(v.get("id", "unknown")) for v in vulns})
            md_lines.append(f"- `{line_name}`: {', '.join(f'`{i}`' for i in ids)}")
        md_lines.append("")

    summary_md = "\n".join(md_lines)
    print(summary_md)

    summary_file = args.summary_file or os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_file:
        with open(summary_file, "a", encoding="utf-8") as fh:
            fh.write(summary_md + "\n")

    if args.manage_issue:
        marker = "<!-- arks:central-security-radar-tracker -->"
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
        tracked = next((i for i in existing if marker in (i.get("body") or "")), None)

        if vulnerable_lines:
            checklist = "\n".join(
                f"- [ ] `{ln}` ({len(vs)} CVE finding(s))"
                for ln, vs in vulnerable_lines
            )
            issue_body = (
                f"{marker}\n"
                f"Central Multi-Branch Upstream Tech Radar detected OSV vulnerabilities.\n\n"
                f"### Remediation Checklist (All Active Lines)\n{checklist}\n\n"
                f"{summary_md}\n"
                f"Fix once with label `port/all-active` (or per-line `port/<branch>`) so every active "
                f"release line returns to OSV CVE-0.\n"
            )
            if tracked:
                run_cmd(
                    [
                        "gh",
                        "issue",
                        "edit",
                        str(tracked["number"]),
                        *repo_flags,
                        "--body",
                        issue_body,
                    ]
                )
            else:
                run_cmd(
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
                        issue_body,
                    ]
                )
        elif tracked:
            run_cmd(
                [
                    "gh",
                    "issue",
                    "close",
                    str(tracked["number"]),
                    *repo_flags,
                    "--comment",
                    "All active release lines now report OSV CVE count `0` in Upstream Tech Radar. Closing tracker.",
                ]
            )

    return 1 if vulnerable_lines else 0


FIXES_ISSUE_RE = re.compile(r"\b(?:fixes|closes|resolves)\s+#(\d+)\b", re.IGNORECASE)
PORTS_SRC_RE = re.compile(r"\bports\s+#(\d+)\b", re.IGNORECASE)


def find_resolved_port_conflict_issues(
    *,
    base_branch: str,
    pr_title: str,
    pr_body: str,
    open_conflict_issues: list[dict[str, Any]],
) -> list[tuple[int, str]]:
    """Return sorted [(issue_number, reason)] of open port-conflict issues resolved by a merged PR."""
    text = f"{pr_title or ''}\n{pr_body or ''}"
    referenced_issues = {int(n) for n in FIXES_ISSUE_RE.findall(text)}
    ported_prs = {int(n) for n in PORTS_SRC_RE.findall(text)}

    matched: dict[int, str] = {}
    for issue in open_conflict_issues:
        labels = {
            (lbl.get("name", "") if isinstance(lbl, dict) else str(lbl))
            for lbl in issue.get("labels", [])
        }
        if labels and "port-conflict" not in labels:
            continue
        num = int(issue["number"])
        body = issue.get("body") or ""
        if num in referenced_issues:
            matched[num] = f"referenced via Fixes/Closes/Resolves #{num}"
            continue
        for src_pr in ported_prs:
            marker = f"<!-- arks:port-conflict:pr-{src_pr}:to-{base_branch} -->"
            if marker in body:
                matched[num] = f"matched port-conflict marker for PR #{src_pr} -> {base_branch}"
                break

    return sorted(matched.items(), key=lambda item: item[0])


def cmd_close_resolved_conflicts(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    active_branches = {line["branch"] for line in active_lines(manifest)}
    repo_flags = ["-R", args.repo] if args.repo else []

    pr = gh_json(
        [
            "pr",
            "view",
            str(args.pr_number),
            *repo_flags,
            "--json",
            "number,baseRefName,title,body,mergedAt,mergeCommit,url",
        ]
    )
    if not pr.get("mergedAt"):
        print(f"PR #{args.pr_number} is not merged; skipping conflict auto-close.")
        return 0

    base_branch = pr.get("baseRefName", "")
    if base_branch not in active_branches:
        print(f"PR #{args.pr_number} merged into non-managed branch '{base_branch}'; skipping.")
        return 0

    open_conflicts = gh_json(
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
            "number,body,labels,url",
        ]
    )
    matches = find_resolved_port_conflict_issues(
        base_branch=base_branch,
        pr_title=pr.get("title", ""),
        pr_body=pr.get("body", ""),
        open_conflict_issues=open_conflicts,
    )
    if not matches:
        print(f"No open port-conflict issues matched merged PR #{args.pr_number} ({base_branch}).")
        return 0

    merge_sha = ((pr.get("mergeCommit") or {}).get("oid") or "")[:8]
    sha_note = f" (`{merge_sha}`)" if merge_sha else ""
    for issue_num, reason in matches:
        comment = (
            f"Resolved on `{base_branch}` by merged PR #{args.pr_number} "
            f"({pr.get('url', '')}){sha_note} — {reason}. Closing port-conflict tracker automatically."
        )
        if args.dry_run:
            print(f"[DRY-RUN] Would close issue #{issue_num}: {comment}")
            continue
        run_cmd(
            [
                "gh",
                "issue",
                "close",
                str(issue_num),
                *repo_flags,
                "--comment",
                comment,
            ]
        )
        print(f"Closed port-conflict issue #{issue_num} ({reason}).")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="arks multi-line maintenance control plane")
    parser.add_argument(
        "--manifest",
        default=str(DEFAULT_MANIFEST),
        help="Path to .github/release-lines.json",
    )
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_mat = sub.add_parser("matrix", help="Emit GitHub Actions JSON matrix")
    p_mat.add_argument("--filter", choices=["cve_scan", "active", "all"], default="cve_scan")
    p_mat.add_argument("--github-output", default=None, help="Append matrix=... to GITHUB_OUTPUT")
    p_mat.set_defaults(func=cmd_matrix)

    p_pol = sub.add_parser("policy-check", help="Validate PR port-intent labels and waiver")
    p_pol.add_argument("--repo", default=None)
    p_pol.add_argument("--pr-number", type=int, default=None)
    p_pol.add_argument("--base", default=None)
    p_pol.add_argument("--title", default=None)
    p_pol.add_argument("--body", default=None)
    p_pol.add_argument("--labels", default=None)
    p_pol.add_argument("--files", nargs="*", default=None)
    p_pol.add_argument("--subjects", nargs="*", default=None)
    p_pol.add_argument("--summary-file", default=None)
    p_pol.set_defaults(func=cmd_policy_check)

    p_port = sub.add_parser("auto-port", help="Cherry-pick merged PR commits to target lines")
    p_port.add_argument("--repo", default=None)
    p_port.add_argument("--pr-number", type=int, required=True)
    p_port.add_argument("--targets", default=None, help="Comma-separated target branch overrides")
    p_port.add_argument("--dry-run", action="store_true")
    p_port.add_argument("--no-auto-merge", action="store_true")
    p_port.add_argument("--fail-on-conflict", action="store_true")
    p_port.set_defaults(func=cmd_auto_port)

    p_tri = sub.add_parser("triage-radar", help="Aggregate multi-branch radar JSON artifacts")
    p_tri.add_argument("--repo", default=None)
    p_tri.add_argument("--artifacts-dir", required=True)
    p_tri.add_argument("--summary-file", default=None)
    p_tri.add_argument("--manage-issue", action="store_true")
    p_tri.set_defaults(func=cmd_triage_radar)

    p_close = sub.add_parser(
        "close-resolved-conflicts",
        help="Close open port-conflict issues resolved by a merged PR on any active line",
    )
    p_close.add_argument("--repo", default=None)
    p_close.add_argument("--pr-number", type=int, required=True)
    p_close.add_argument("--dry-run", action="store_true")
    p_close.set_defaults(func=cmd_close_resolved_conflicts)

    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
