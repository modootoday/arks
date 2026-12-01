#!/usr/bin/env python3
"""Pre-tag release cadence, batching, and changelog readiness gate.

Enforces the normative release cadence policy declared in `.github/release-lines.json`
(`release_policy`) and `.spec/sot/external-distribution-and-registry-publishing.sot.md` (§5.1):
  1. Valid SemVer tag `vX.Y.Z` matching Cargo.toml workspace version.
  2. Non-empty, English-only, placeholder-free `## [X.Y.Z]` entry in CHANGELOG.md.
  3. At least one user-visible product code change (`crates/`, `packaging/`, `deploy/`)
     since the previous tag (unless explicitly waived via `owner-override`).
  4. Minimum cooldown (default 7 calendar days) since the previous public release tag on the
     same major series for `scheduled` releases; shorter intervals require an explicit
     `expedited` class (`cve-security`, `p0-integrity-data-loss`, `severe-regression`) or
     `owner-override` with a documented rationale.

Cite:
  .spec/sot/external-distribution-and-registry-publishing.sot.md (§5.1)
  .spec/sot/multi-line-maintenance-and-session-topology.sot.md (§3.4)
"""

from __future__ import annotations

import argparse
import datetime as dt
import importlib.util
import json
import pathlib
import re
import subprocess
import sys
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = REPO_ROOT / ".github" / "release-lines.json"
DEFAULT_CHANGELOG = REPO_ROOT / "CHANGELOG.md"
DEFAULT_CARGO_TOML = REPO_ROOT / "Cargo.toml"

VALID_RELEASE_CLASSES = ("scheduled", "expedited", "owner-override")


def _load_extractor() -> Any:
    path = pathlib.Path(__file__).resolve().with_name("extract-release-notes.py")
    spec = importlib.util.spec_from_file_location("extract_release_notes", str(path))
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def load_release_policy(manifest_path: pathlib.Path = DEFAULT_MANIFEST) -> dict[str, Any]:
    """Load `release_policy` from `.github/release-lines.json` with safe defaults."""
    defaults: dict[str, Any] = {
        "canonical_changelog_branch": "main",
        "regular_patch_min_cooldown_days": 7,
        "require_product_code_changes": True,
        "product_code_prefixes": ["crates/", "packaging/", "deploy/"],
        "expedited_classes": [
            "cve-security",
            "p0-integrity-data-loss",
            "severe-regression",
            "owner-override",
        ],
        "require_changelog_entry": True,
        "require_main_ledger_sync": True,
        "default_dogfood_release_mode": "BATCH_UNRELEASED",
    }
    if not manifest_path.is_file():
        return defaults
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    merged = dict(defaults)
    merged.update(data.get("release_policy") or {})
    return merged


def parse_workspace_version(cargo_toml_text: str) -> str:
    m = re.search(
        r"\[workspace\.package\][\s\S]*?^version\s*=\s*\"([^\"]+)\"",
        cargo_toml_text,
        re.MULTILINE,
    )
    return m.group(1).strip() if m else ""


def run_git(args: list[str], *, cwd: pathlib.Path = REPO_ROOT) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout.strip()


def find_previous_series_tag(
    target_version: str,
    *,
    cwd: pathlib.Path = REPO_ROOT,
) -> str | None:
    """Return the highest git tag `v*` strictly lower than `target_version` in the same major line."""
    ext = _load_extractor()
    target_key = ext.semver_sort_key(target_version)
    target_major = target_key[0]
    out = run_git(["tag", "--list", "v*"], cwd=cwd)
    candidates: list[tuple[tuple[int, int, int, int, str], str]] = []
    for raw in out.splitlines():
        t = raw.strip()
        if not t.startswith("v"):
            continue
        ver = t[1:]
        if not ext.SEMVER_RE.match(ver):
            continue
        key = ext.semver_sort_key(ver)
        if key[0] == target_major and key < target_key:
            candidates.append((key, t))
    if not candidates:
        return None
    candidates.sort(key=lambda item: item[0])
    return candidates[-1][1]


def git_tag_timestamp_utc(tag: str, *, cwd: pathlib.Path = REPO_ROOT) -> dt.datetime:
    """Return the UTC commit/tagger timestamp of a git tag."""
    # %(creatordate:unix) works for both annotated and lightweight tags
    raw = run_git(["for-each-ref", "--format=%(creatordate:unix)", f"refs/tags/{tag}"], cwd=cwd)
    if not raw:
        raw = run_git(["show", "-s", "--format=%ct", f"{tag}^{{commit}}"], cwd=cwd)
    return dt.datetime.fromtimestamp(int(raw.strip()), tz=dt.timezone.utc)


def git_changed_files_since(
    previous_tag: str,
    *,
    head_ref: str = "HEAD",
    cwd: pathlib.Path = REPO_ROOT,
) -> list[str]:
    out = run_git(["diff", "--name-only", f"{previous_tag}..{head_ref}"], cwd=cwd)
    return [ln.strip() for ln in out.splitlines() if ln.strip()]


def evaluate_release_cadence(
    *,
    tag: str,
    cargo_toml_text: str,
    changelog_text: str,
    policy: dict[str, Any],
    release_class: str = "scheduled",
    expedited_class: str | None = None,
    expedited_reason: str | None = None,
    previous_tag: str | None = None,
    previous_tag_time: dt.datetime | None = None,
    changed_files: list[str] | None = None,
    now_utc: dt.datetime | None = None,
) -> dict[str, Any]:
    """Evaluate release readiness and cadence policy deterministically."""
    ext = _load_extractor()
    errors: list[str] = []
    warnings: list[str] = []

    norm_tag, norm_ver = ext.normalize_tag_and_version(tag=tag)
    if release_class not in VALID_RELEASE_CLASSES:
        errors.append(
            f"invalid release_class {release_class!r}; expected one of {', '.join(VALID_RELEASE_CLASSES)}"
        )

    # 1. Cargo.toml version match
    ws_version = parse_workspace_version(cargo_toml_text)
    if ws_version != norm_ver:
        errors.append(
            f"Cargo.toml workspace version ({ws_version or 'missing'}) does not match target tag {norm_tag}"
        )

    # 2. Fail-closed CHANGELOG.md validation
    changelog_meta: dict[str, Any] | None = None
    if policy.get("require_changelog_entry", True):
        try:
            _, changelog_meta = ext.render_release_notes(
                changelog_text,
                tag=norm_tag,
                previous_tag=previous_tag,
            )
        except ValueError as exc:
            errors.append(f"CHANGELOG validation failed: {exc}")

    # 3. Product code change check
    product_prefixes = tuple(policy.get("product_code_prefixes") or ("crates/", "packaging/", "deploy/"))
    product_files: list[str] = []
    if changed_files is not None:
        product_files = [
            f for f in changed_files if any(f.startswith(pfx) for pfx in product_prefixes)
        ]
        if policy.get("require_product_code_changes", True) and not product_files:
            if release_class == "owner-override":
                warnings.append(
                    f"no product-code changes under {product_prefixes} since {previous_tag}; waived by owner-override"
                )
            else:
                errors.append(
                    f"no user-visible product changes under {list(product_prefixes)} since {previous_tag or 'previous tag'}; "
                    "spec/docs/CI/harness-only changes must not cut a binary/crate release"
                )

    # 4. Cooldown & expedited-class check
    min_days = float(policy.get("regular_patch_min_cooldown_days", 7))
    allowed_expedited = list(policy.get("expedited_classes") or [])
    now = now_utc or dt.datetime.now(dt.timezone.utc)
    elapsed_days: float | None = None
    if previous_tag_time is not None:
        elapsed_days = round((now - previous_tag_time).total_seconds() / 86400.0, 2)

    reason_clean = (expedited_reason or "").strip()
    if release_class == "scheduled":
        if elapsed_days is not None and elapsed_days < min_days:
            remaining = round(min_days - elapsed_days, 2)
            errors.append(
                f"cooldown not satisfied for scheduled release {norm_tag}: only {elapsed_days:.2f}d "
                f"elapsed since {previous_tag} (minimum {min_days:.0f}d; {remaining:.2f}d remaining). "
                "Batch changes under CHANGELOG.md [Unreleased] or specify --release-class expedited "
                "with a qualifying expedited class (cve-security, p0-integrity-data-loss, severe-regression) "
                "or --release-class owner-override."
            )
    elif release_class == "expedited":
        if not expedited_class or expedited_class not in allowed_expedited:
            errors.append(
                f"expedited release requires --expedited-class in {allowed_expedited} (got {expedited_class!r})"
            )
        if not reason_clean:
            errors.append("expedited release requires a non-empty --expedited-reason")
    elif release_class == "owner-override":
        if not reason_clean:
            errors.append("owner-override release requires a non-empty --expedited-reason")

    return {
        "ok": len(errors) == 0,
        "tag": norm_tag,
        "version": norm_ver,
        "workspace_version": ws_version,
        "release_class": release_class,
        "expedited_class": expedited_class,
        "expedited_reason": reason_clean or None,
        "previous_tag": previous_tag,
        "elapsed_days": elapsed_days,
        "min_cooldown_days": min_days,
        "product_change_count": len(product_files),
        "changelog_meta": changelog_meta,
        "errors": errors,
        "warnings": warnings,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify release cadence cooldown, product value, and CHANGELOG readiness before tagging"
    )
    parser.add_argument("--tag", required=True, help="Target release tag (e.g. v1.3.6)")
    parser.add_argument(
        "--release-class",
        default="scheduled",
        choices=list(VALID_RELEASE_CLASSES),
        help="Release cadence class (default: scheduled)",
    )
    parser.add_argument(
        "--expedited-class",
        default=None,
        help="Qualifying expedited class when --release-class=expedited",
    )
    parser.add_argument(
        "--expedited-reason",
        default=None,
        help="Documented rationale required for expedited or owner-override releases",
    )
    parser.add_argument("--manifest", default=str(DEFAULT_MANIFEST))
    parser.add_argument("--changelog", default=str(DEFAULT_CHANGELOG))
    parser.add_argument("--cargo-toml", default=str(DEFAULT_CARGO_TOML))
    parser.add_argument("--previous-tag", default=None)
    parser.add_argument("--head-ref", default="HEAD")
    parser.add_argument("--now-utc", default=None, help="ISO-8601 UTC override for tests")
    parser.add_argument("--skip-git", action="store_true", help="Skip git tag/diff lookups")
    parser.add_argument("--json", action="store_true", help="Print JSON report")
    args = parser.parse_args(argv)

    policy = load_release_policy(pathlib.Path(args.manifest))
    cargo_text = pathlib.Path(args.cargo_toml).read_text(encoding="utf-8")
    changelog_text = pathlib.Path(args.changelog).read_text(encoding="utf-8")

    ext = _load_extractor()
    _, norm_ver = ext.normalize_tag_and_version(tag=args.tag)

    prev_tag = args.previous_tag
    prev_time: dt.datetime | None = None
    changed_files: list[str] | None = None
    if not args.skip_git:
        if prev_tag is None:
            prev_tag = find_previous_series_tag(norm_ver)
        if prev_tag:
            prev_time = git_tag_timestamp_utc(prev_tag)
            changed_files = git_changed_files_since(prev_tag, head_ref=args.head_ref)

    now_utc = (
        dt.datetime.fromisoformat(args.now_utc.replace("Z", "+00:00"))
        if args.now_utc
        else dt.datetime.now(dt.timezone.utc)
    )

    result = evaluate_release_cadence(
        tag=args.tag,
        cargo_toml_text=cargo_text,
        changelog_text=changelog_text,
        policy=policy,
        release_class=args.release_class,
        expedited_class=args.expedited_class,
        expedited_reason=args.expedited_reason,
        previous_tag=prev_tag,
        previous_tag_time=prev_time,
        changed_files=changed_files,
        now_utc=now_utc,
    )

    if args.json:
        print(json.dumps(result, indent=2))
    else:
        status = "PASS" if result["ok"] else "FAIL"
        print(
            f"{status}: release cadence check for {result['tag']} "
            f"(class={result['release_class']}, prev={result['previous_tag']}, "
            f"elapsed_days={result['elapsed_days']}, product_files={result['product_change_count']})"
        )
        for w in result["warnings"]:
            print(f"WARN: {w}", file=sys.stderr)
        for e in result["errors"]:
            print(f"ERROR: {e}", file=sys.stderr)

    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
