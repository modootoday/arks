#!/usr/bin/env python3
"""Promote a Docker scale-benchmark receipt (`arks-scale-bench/v1`) to .spec/evidence/ and charts."""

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


def render_suite_chart(receipt: dict, evidence_rel: str, suite: str, title: str) -> str:
    env = receipt["environment"]
    items = [w for w in receipt["workloads"] if w["suite"] == suite]
    labels = [w["label"] for w in items]
    git_vals = [round(float(w["git_ms"]), 1) for w in items]
    arks_vals = [round(float(w["arks_ms"]), 1) for w in items]
    lines = [
        f"# {title}",
        f"# Source: {evidence_rel}/receipt.json",
        f"# Venue: Docker cgroup ({env.get('arks_version')} vs {env.get('stock_git')}, cgroup_mem={env.get('cgroup_memory')})",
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
    parser = argparse.ArgumentParser(description="Promote Docker scale benchmark receipt")
    parser.add_argument("--src-dir", type=pathlib.Path, default=ROOT / "verify" / "out" / "scale-bench")
    parser.add_argument("--slug", required=True)
    parser.add_argument("--skip-charts", action="store_true")
    args = parser.parse_args()

    receipt_path = args.src_dir / "receipt.json"
    if not receipt_path.is_file():
        print(f"ERROR: missing receipt at {receipt_path}", file=sys.stderr)
        return 1
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    if receipt.get("schema") != "arks-scale-bench/v1":
        print(f"ERROR: unexpected schema {receipt.get('schema')!r}", file=sys.stderr)
        return 1
    if not receipt.get("environment", {}).get("in_docker", False):
        print("ERROR: refusing to promote non-Docker scale receipt", file=sys.stderr)
        return 1

    ts_prefix = parse_timestamp_prefix(receipt["timestamp_utc"])
    folder_name = f"{ts_prefix}-{args.slug}"
    dest_dir = ROOT / ".spec" / "evidence" / folder_name
    dest_dir.mkdir(parents=True, exist_ok=True)
    evidence_rel = f".spec/evidence/{folder_name}"

    for fname in ("receipt.json", "report.md"):
        src_f = args.src_dir / fname
        if src_f.is_file():
            shutil.copyfile(src_f, dest_dir / fname)

    if not args.skip_charts:
        charts_dir = ROOT / "docs" / "_data" / "charts"
        charts_dir.mkdir(parents=True, exist_ok=True)
        (charts_dir / "scale-bench-monorepo.yml").write_text(
            render_suite_chart(
                receipt,
                evidence_rel,
                "monorepo_10k",
                "Docker cgroup 10,002-file monorepo scale benchmark — wall-clock (ms)",
            ),
            encoding="utf-8",
        )
        (charts_dir / "scale-bench-deep.yml").write_text(
            render_suite_chart(
                receipt,
                evidence_rel,
                "deep_1000",
                "Docker cgroup 1,000-commit packed history scale benchmark — wall-clock (ms)",
            ),
            encoding="utf-8",
        )
        print("Updated charts: docs/_data/charts/scale-bench-{monorepo,deep}.yml")

    s = receipt["summary"]
    print(
        f"Promoted scale receipt to {evidence_rel} "
        f"(<=1.0x={s['faster_or_equal_count']}/{s['total_workloads']}, "
        f">1.20x={s['over_1_20x_count']}, geomean={s['geomean_ratio']}x, "
        f"pack_ratio={s['deep_repack_pack_ratio']}x, targets_met={s['all_targets_met']})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
