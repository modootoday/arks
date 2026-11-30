#!/usr/bin/env python3
"""Promote a Docker overload stress receipt into .spec/evidence/ and refresh public chart YAML.

Reads `verify/out/stress-<profile>/{receipt.json, telemetry.csv, report.md}`, verifies the
`arks-stress-receipt/v1` schema and Docker isolation flag, writes curated evidence under
`.spec/evidence/<YYYYMMDDHHMMSS>-<slug>/` (including a machine-readable `findings.json`),
and deterministically regenerates `docs/_data/charts/stress-contention-*.yml`.

Usage:
  python3 verify/stress/promote-receipt.py \
    --src-dir verify/out/stress-overload \
    --slug v1-2-0-stress-overload-baseline
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import shutil
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]


def parse_timestamp_prefix(ts_utc: str) -> str:
    digits = re.sub(r"[^0-9]", "", ts_utc)
    if len(digits) < 14:
        raise ValueError(f"Unexpected timestamp_utc format: {ts_utc!r}")
    return digits[:14]


def detect_findings(receipt: dict, extra_findings: list[dict]) -> list[dict]:
    """Derive objective open findings from a stress receipt without fabricating PASS."""
    findings: list[dict] = []
    scenarios = receipt.get("scenarios", {})

    # S5c: RLIMIT_NOFILE FD exhaustion survival (P0)
    s5 = scenarios.get("S5", {})
    s5c = s5.get("S5c_low_nofile_128", {})
    if s5c and not s5c.get("pass", True):
        findings.append(
            {
                "id": "F1",
                "severity": "P0",
                "status": "open",
                "scenario": "S5c",
                "title": "HTTP accept loop exits on EMFILE (os error 24) under low RLIMIT_NOFILE",
                "location": "crates/arks-server/src/serve.rs:184,243",
                "observed": (
                    f"RLIMIT_NOFILE={s5c.get('nofile_limit')} with {s5c.get('attempted_conns')} "
                    f"connections terminated arks serve (exit_code={s5c.get('exit_code')})"
                ),
                "remediation": (
                    "Treat transient accept() OS errors (EMFILE/ENFILE/ECONNABORTED/EINTR) with "
                    "brief backoff instead of exiting serve_http_with_opts; use thread::Builder::spawn "
                    "fail-closed 503 on thread exhaustion."
                ),
            }
        )

    # S2: Slowloris cumulative header-read timeout (P1)
    s2 = scenarios.get("S2", {})
    slowloris = s2.get("slowloris", {})
    if slowloris and slowloris.get("completed_200", 0) > 0:
        findings.append(
            {
                "id": "F2",
                "severity": "P1",
                "status": "open",
                "scenario": "S2",
                "title": "Slowloris partial-header dribble pins concurrency slots without cumulative header deadline",
                "location": "crates/arks-server/src/serve.rs:315,344-366",
                "observed": (
                    f"{slowloris.get('completed_200')} Slowloris clients held slots for 2s+ and "
                    f"completed HTTP 200 while pushing flood clients to {s2.get('status_counts', {}).get('503', 0)} 503s"
                ),
                "remediation": (
                    "Enforce cumulative header-read deadline (ARKS_HTTP_HEADER_TIMEOUT_SECS) and "
                    "evict slow header dribbles with HTTP 408 Request Timeout."
                ),
            }
        )

    # S5a: Post-SIGKILL dead-PID .store.json.*.tmp startup GC (P3)
    s5a = s5.get("S5a_sigkill_crash", {})
    s5a_int = s5a.get("integrity", {})
    if s5a_int and s5a_int.get("orphan_tmps", 0) > 0:
        findings.append(
            {
                "id": "F4",
                "severity": "P3",
                "status": "open",
                "scenario": "S5a",
                "title": "SIGKILL mid-write leaves dead-PID .store.json.*.tmp files uncollected on restart",
                "location": "crates/arks-server/src/web_ui/store.rs:412",
                "observed": (
                    f"{s5a_int.get('orphan_tmps')} leftover temp files after 3 SIGKILL cycles "
                    f"(canonical store.json 100% intact, {s5a.get('persisted_after_restart')}/"
                    f"{s5a.get('accepted_before_kill')} persisted)"
                ),
                "remediation": (
                    "Sweep stale .store.json.<dead_pid>.*.tmp files during server startup / store init "
                    "without touching live PIDs or canonical store.json."
                ),
            }
        )

    # Catch-all for any other failed scenario invariant (S1, S2, S3, S4, S5a/b/d, S6)
    for sc_key, sc_val in scenarios.items():
        if sc_key == "S5":
            for sub_key in ("S5a_sigkill_crash", "S5b_enospc_full_disk", "S5d_live_sighup_storm"):
                sub = sc_val.get(sub_key, {})
                if sub and not sub.get("pass", True):
                    findings.append(
                        {
                            "id": f"F-{sub_key}",
                            "severity": "P0",
                            "status": "open",
                            "scenario": sub_key,
                            "title": f"Chaos invariant failed in {sub_key}",
                            "observed": json.dumps(sub, sort_keys=True),
                        }
                    )
        elif not sc_val.get("pass", True):
            findings.append(
                {
                    "id": f"F-{sc_key}",
                    "severity": "P0",
                    "status": "open",
                    "scenario": sc_key,
                    "title": f"Survival invariant failed in {sc_key}",
                    "observed": json.dumps(sc_val.get("invariants", {}), sort_keys=True),
                }
            )

    seen_ids = {f["id"] for f in findings}
    for ef in extra_findings:
        if ef.get("id") not in seen_ids:
            findings.append(ef)
            seen_ids.add(ef.get("id"))

    sev_rank = {"P0": 0, "P1": 1, "P2": 2, "P3": 3}
    findings.sort(key=lambda f: (sev_rank.get(f.get("severity", "P3"), 9), f.get("id", "")))
    return findings


def render_s1_chart_yaml(
    receipt: dict,
    evidence_rel: str,
    metric_key: str,
    title_comment: str,
) -> str:
    waves = receipt.get("scenarios", {}).get("S1", {}).get("waves", [])
    worker_counts = sorted({int(w["workers"]) for w in waves})
    modes = [
        ("stock_git_shared", "Stock Git (shared)"),
        ("arks_shared", "arks (shared)"),
        ("arks_coordinated_worktrees", "arks (worktree + lease)"),
    ]
    lookup = {(int(w["workers"]), w["mode"]): w for w in waves}
    env = receipt.get("environment", {})
    lines = [
        f"# {title_comment}",
        f"# Source: {evidence_rel}/receipt.json",
        f"# Venue: Docker cgroup ({env.get('arks_version')} vs {env.get('stock_git')}, "
        f"cgroup_mem={env.get('cgroup_memory')}, nofile={env.get('nofile_limit')})",
        "label: Concurrent agents",
        "labels:",
    ]
    for wc in worker_counts:
        lines.append(f"  - {wc} workers")
    lines.append("series:")
    for mode_key, display in modes:
        vals = [lookup[(wc, mode_key)][metric_key] for wc in worker_counts]
        vals_str = ", ".join(str(v) for v in vals)
        lines.append(f"  - name: {display}")
        lines.append(f"    values: [{vals_str}]")
    return "\n".join(lines) + "\n"


def render_s4_chart_yaml(receipt: dict, evidence_rel: str) -> str:
    s4 = receipt["scenarios"]["S4"]
    g_ops = s4["stock_git"]["ops"]
    a_ops = s4["arks"]["ops"]
    env = receipt.get("environment", {})
    rows = [
        ("add_initial", "Initial add"),
        ("commit_initial", "Initial commit"),
        ("status_clean", "Status (clean)"),
        ("status_dirty", "Status (dirty)"),
        ("diff_stat", "Diff --stat"),
        ("repack", "Repack -ad"),
        ("clone_bare", "Clone --bare"),
    ]
    labels = [label for _, label in rows]
    git_vals = [round(float(g_ops[k]["wall_ms"]), 1) for k, _ in rows]
    arks_vals = [round(float(a_ops[k]["wall_ms"]), 1) for k, _ in rows]
    lines = [
        f"# Docker cgroup {s4['total_files']}-file monorepo stress — wall-clock (ms)",
        f"# Source: {evidence_rel}/receipt.json",
        f"# Venue: Docker cgroup ({env.get('arks_version')} vs {env.get('stock_git')}, "
        f"cgroup_mem={env.get('cgroup_memory')})",
        "label: Operation",
        "labels:",
    ]
    for lb in labels:
        lines.append(f"  - {lb}")
    lines.extend(
        [
            "series:",
            "  - name: Stock Git (ms)",
            f"    values: [{', '.join(str(v) for v in git_vals)}]",
            "  - name: arks (ms)",
            f"    values: [{', '.join(str(v) for v in arks_vals)}]",
        ]
    )
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description="Promote Docker stress receipt to .spec/evidence and docs charts")
    parser.add_argument("--src-dir", type=pathlib.Path, default=ROOT / "verify" / "out" / "stress-overload")
    parser.add_argument("--slug", required=True, help="Evidence folder suffix, e.g. v1-2-0-stress-overload-baseline")
    parser.add_argument("--extra-findings-json", type=pathlib.Path, default=None)
    parser.add_argument("--skip-charts", action="store_true", help="Promote evidence only without regenerating docs/_data/charts")
    parser.add_argument("--allow-host", action="store_true", help="Allow non-Docker receipt (not recommended)")
    args = parser.parse_args()

    receipt_path = args.src_dir / "receipt.json"
    if not receipt_path.is_file():
        print(f"ERROR: missing receipt at {receipt_path}", file=sys.stderr)
        return 1

    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    if receipt.get("schema") != "arks-stress-receipt/v1":
        print(f"ERROR: unexpected receipt schema: {receipt.get('schema')}", file=sys.stderr)
        return 1
    if not receipt.get("environment", {}).get("in_docker", False) and not args.allow_host:
        print("ERROR: refusing to promote non-Docker stress receipt without --allow-host", file=sys.stderr)
        return 1

    extra_findings: list[dict] = []
    if args.extra_findings_json and args.extra_findings_json.is_file():
        extra_findings = json.loads(args.extra_findings_json.read_text(encoding="utf-8"))

    ts_prefix = parse_timestamp_prefix(receipt["timestamp_utc"])
    folder_name = f"{ts_prefix}-{args.slug}"
    dest_dir = ROOT / ".spec" / "evidence" / folder_name
    dest_dir.mkdir(parents=True, exist_ok=True)
    evidence_rel = f".spec/evidence/{folder_name}"

    for fname in ("receipt.json", "telemetry.csv", "report.md"):
        src_f = args.src_dir / fname
        if src_f.is_file():
            shutil.copyfile(src_f, dest_dir / fname)

    findings = detect_findings(receipt, extra_findings)
    open_findings = [f for f in findings if f.get("status") == "open"]
    findings_doc = {
        "schema": "arks-stress-findings/v1",
        "source_receipt": f"{evidence_rel}/receipt.json",
        "timestamp_utc": receipt["timestamp_utc"],
        "arks_version": receipt["environment"]["arks_version"],
        "overall_pass": receipt["overall_pass"],
        "open_findings_count": len(open_findings),
        "by_severity": {
            sev: sum(1 for f in open_findings if f.get("severity") == sev)
            for sev in ("P0", "P1", "P2", "P3")
        },
        "findings": findings,
    }
    (dest_dir / "findings.json").write_text(json.dumps(findings_doc, indent=2) + "\n", encoding="utf-8")

    if not args.skip_charts:
        charts_dir = ROOT / "docs" / "_data" / "charts"
        charts_dir.mkdir(parents=True, exist_ok=True)
        if "S1" in receipt.get("scenarios", {}):
            rate_yml = render_s1_chart_yaml(
                receipt,
                evidence_rel,
                "success_rate_pct",
                "Docker cgroup overload stress — multi-agent commit success rate (%)",
            )
            cps_yml = render_s1_chart_yaml(
                receipt,
                evidence_rel,
                "commits_per_sec",
                "Docker cgroup overload stress — multi-agent effective throughput (commits/s)",
            )
            (charts_dir / "stress-contention-rate.yml").write_text(rate_yml, encoding="utf-8")
            (charts_dir / "stress-contention-cps.yml").write_text(cps_yml, encoding="utf-8")
            print("Updated charts: docs/_data/charts/stress-contention-{rate,cps}.yml")
        if "S4" in receipt.get("scenarios", {}):
            s4_yml = render_s4_chart_yaml(receipt, evidence_rel)
            (charts_dir / "stress-monorepo-s4.yml").write_text(s4_yml, encoding="utf-8")
            print("Updated chart: docs/_data/charts/stress-monorepo-s4.yml")

    print(
        f"Promoted stress receipt to {evidence_rel} "
        f"(overall_pass={receipt['overall_pass']}, open_findings={len(open_findings)})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
