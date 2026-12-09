#!/usr/bin/env python3
"""Render dry-run Homebrew Tap, Scoop Bucket, and automated release-sync plan.

Reuses the canonical rendering logic from `packaging/homebrew/render_formula.py`
and `packaging/scoop/render_manifest.py` to produce:
  - `Formula/arks.rb`
  - `bucket/arks.json`
  - `sync-plan.json` (pull-based PR sync workflow template and artifact digests)

Strictly offline dry-run: NEVER pushes, opens PRs, or modifies external repos.
Zero external Python dependencies (stdlib only).
Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import re
from pathlib import Path
from types import ModuleType

REPO_ROOT = Path(__file__).resolve().parents[2]
UPSTREAM_REPO = "modootoday/arks"
HOMEBREW_TAP_REPO = "modootoday/homebrew-tap"
SCOOP_BUCKET_REPO = "modootoday/scoop-bucket"


def _load_module(module_name: str, script_path: Path) -> ModuleType:
    spec = importlib.util.spec_from_file_location(module_name, script_path)
    if spec is None or spec.loader is None:
        raise SystemExit(f"FAIL: unable to load module from {script_path}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def read_workspace_version() -> str:
    cargo_toml = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', cargo_toml, re.MULTILINE)
    if not match:
        raise SystemExit("FAIL: unable to read workspace version from Cargo.toml")
    return match.group(1)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def render_sync_bundle(
    *,
    checksums_path: Path,
    out_dir: Path,
    tag: str | None = None,
    version: str | None = None,
) -> dict:
    hb_mod = _load_module("arks_render_formula", REPO_ROOT / "packaging" / "homebrew" / "render_formula.py")
    scoop_mod = _load_module("arks_render_manifest", REPO_ROOT / "packaging" / "scoop" / "render_manifest.py")

    ws_version = read_workspace_version()
    resolved_tag = tag or f"v{ws_version}"
    resolved_version = version or resolved_tag.lstrip("v")

    sums = hb_mod.parse_checksums(checksums_path)
    formula_text = hb_mod.render_formula(tag=resolved_tag, version=resolved_version, sums=sums)
    manifest_obj = scoop_mod.render_manifest(tag=resolved_tag, version=resolved_version, sums=sums)
    manifest_text = json.dumps(manifest_obj, indent=2) + "\n"

    formula_rel = "Formula/arks.rb"
    manifest_rel = "bucket/arks.json"
    formula_out = out_dir / formula_rel
    manifest_out = out_dir / manifest_rel
    plan_out = out_dir / "sync-plan.json"

    formula_out.parent.mkdir(parents=True, exist_ok=True)
    manifest_out.parent.mkdir(parents=True, exist_ok=True)
    formula_out.write_text(formula_text, encoding="utf-8", newline="\n")
    manifest_out.write_text(manifest_text, encoding="utf-8", newline="\n")

    sync_plan = {
        "schema_version": "1.0",
        "mode": "dry_run",
        "push_executed": False,
        "external_repos_modified": False,
        "upstream_repo": UPSTREAM_REPO,
        "tag": resolved_tag,
        "version": resolved_version,
        "targets": {
            "homebrew_tap": {
                "repository": HOMEBREW_TAP_REPO,
                "target_path": formula_rel,
                "rendered_artifact": formula_rel,
                "rendered_sha256": sha256_bytes(formula_text.encode("utf-8")),
                "branch_template": f"sync/arks-{resolved_tag}",
                "auth_model": "pull-based-github-token",
                "workflow_file": ".github/workflows/sync-formulae.yml",
                "commit_message": f"chore(formula): sync arks {resolved_tag}",
                "pr_title": f"chore(formula): sync arks {resolved_tag}",
            },
            "scoop_bucket": {
                "repository": SCOOP_BUCKET_REPO,
                "target_path": manifest_rel,
                "rendered_artifact": manifest_rel,
                "rendered_sha256": sha256_bytes(manifest_text.encode("utf-8")),
                "branch_template": f"sync/arks-{resolved_tag}",
                "auth_model": "pull-based-github-token",
                "workflow_file": ".github/workflows/sync-manifests.yml",
                "commit_message": f"chore(bucket): sync arks {resolved_tag}",
                "pr_title": f"chore(bucket): sync arks {resolved_tag}",
            },
        },
        "workflow_template": {
            "trigger": ["schedule", "workflow_dispatch"],
            "permissions": {"contents": "write", "pull-requests": "write"},
            "cross_repo_pat_required": False,
            "steps": [
                "Fetch SHA256SUMS from published upstream GitHub Release tag",
                "Render Formula/arks.rb and bucket/arks.json deterministically",
                "Validate Ruby syntax (ruby -c) and JSON schema locally",
                "Open pull request on target repo branch using ephemeral GITHUB_TOKEN",
            ],
        },
    }

    plan_out.write_text(json.dumps(sync_plan, indent=2) + "\n", encoding="utf-8", newline="\n")
    return sync_plan


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Render dry-run Homebrew tap formula, Scoop manifest, and release-sync plan"
    )
    parser.add_argument("--tag", default=None, help="GitHub release tag (default: v<workspace-version>)")
    parser.add_argument("--version", default=None, help="Release version (default: tag without leading v)")
    parser.add_argument("--checksums", type=Path, required=True, help="Path to SHA256SUMS file")
    parser.add_argument("--out-dir", type=Path, required=True, help="Output directory for dry-run artifacts")
    args = parser.parse_args(argv)

    plan = render_sync_bundle(
        checksums_path=args.checksums,
        out_dir=args.out_dir,
        tag=args.tag,
        version=args.version,
    )
    print(
        f"rendered dry-run sync bundle in {args.out_dir} "
        f"(tag={plan['tag']}, version={plan['version']}, push_executed={plan['push_executed']})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
