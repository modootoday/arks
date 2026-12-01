#!/usr/bin/env python3
"""Deterministic, idempotent post-release ledger & public-surface sync to `main`.

Synchronizes shipped release sections from a release tag/branch (e.g. `v1.3.5` on `v1.0`)
into the repository's default branch (`main`):
  1. `CHANGELOG.md` — inserts or updates every requested `## [X.Y.Z]` section in descending
     SemVer order directly below `## [Unreleased]`, preserving `[Unreleased]` and all older
     release entries verbatim.
  2. `SECURITY.md` — updates the `1.x` GA LTS current release reference (`current vX.Y.Z`).
  3. `docs/index.md` — updates `softwareVersion: "X.Y.Z"` in landing schema frontmatter.
  4. `docs/release.md` — updates `latest live tag`, example next tag, `1.x` GA LTS range, and
     all live channel rows (GitHub Releases, Homebrew, Scoop, GHCR, crates.io, PyPI, npm,
     RubyGems).

Cite:
  .spec/sot/multi-line-maintenance-and-session-topology.sot.md (§3.3)
  .spec/sot/external-distribution-and-registry-publishing.sot.md (§5.3)
  .spec/sot/public-surface.sot.md (Rule 36)
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import pathlib
import re
import subprocess
import sys
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]


def _load_extractor() -> Any:
    path = pathlib.Path(__file__).resolve().with_name("extract-release-notes.py")
    spec = importlib.util.spec_from_file_location("extract_release_notes", str(path))
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def run_git(args: list[str], *, cwd: pathlib.Path = REPO_ROOT) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout


def next_patch_tag(version: str) -> str:
    ext = _load_extractor()
    m = ext.SEMVER_RE.match(version)
    if not m:
        return f"v{version}"
    return f"v{m.group('major')}.{m.group('minor')}.{int(m.group('patch')) + 1}"


def merge_changelog_sections(
    target_changelog: str,
    incoming_sections: dict[str, str],
) -> tuple[str, list[str], list[str]]:
    """Idempotently merge `incoming_sections` (`{version: raw_section}`) into `target_changelog`.

    Returns `(updated_text, inserted_versions, updated_versions)`.
    """
    ext = _load_extractor()
    lines = target_changelog.splitlines()
    parsed = ext.parse_changelog_sections(target_changelog)
    if not parsed:
        raise ValueError("target CHANGELOG.md has no `## [...]` sections")

    first_heading_idx = parsed[0]["start_line"] - 1
    preamble = "\n".join(lines[:first_heading_idx]).rstrip()

    unreleased_raw: str | None = None
    existing_by_ver: dict[str, str] = {}
    for sec in parsed:
        ver = sec["version"]
        if ver.lower() == "unreleased":
            unreleased_raw = sec["raw"].rstrip()
        else:
            existing_by_ver[ver] = sec["raw"].rstrip()

    inserted: list[str] = []
    updated: list[str] = []
    for ver, raw_sec in incoming_sections.items():
        clean_raw = raw_sec.strip()
        if ver not in existing_by_ver:
            existing_by_ver[ver] = clean_raw
            inserted.append(ver)
        elif existing_by_ver[ver] != clean_raw:
            existing_by_ver[ver] = clean_raw
            updated.append(ver)

    ordered_versions = sorted(existing_by_ver.keys(), key=ext.semver_sort_key, reverse=True)

    blocks: list[str] = []
    if preamble:
        blocks.append(preamble)
    if unreleased_raw is not None:
        blocks.append(unreleased_raw)
    for ver in ordered_versions:
        blocks.append(existing_by_ver[ver])

    merged_text = "\n\n".join(blocks).rstrip() + "\n"
    return merged_text, sorted(inserted, key=ext.semver_sort_key), sorted(updated, key=ext.semver_sort_key)


def sync_security_md(text: str, *, live_version: str) -> str:
    """Update the `1.x` GA LTS current release version in SECURITY.md."""
    live_tag = f"v{live_version}"
    updated = re.sub(
        r"(\|`1\.x`\s*\(current\s+)`v\d+\.\d+\.\d+`(,\s*starting at `v1\.0\.0`\))",
        rf"\g<1>`{live_tag}`\g<2>",
        text,
    )
    updated = re.sub(
        r"(\|\s*`1\.x`\s*\(current\s+)`v\d+\.\d+\.\d+`(,\s*starting at `v1\.0\.0`\))",
        rf"\g<1>`{live_tag}`\g<2>",
        updated,
    )
    return updated


def sync_docs_index_md(text: str, *, live_version: str) -> str:
    """Update `softwareVersion: "X.Y.Z"` in docs/index.md frontmatter."""
    return re.sub(
        r'^(\s*softwareVersion:\s*)"\d+\.\d+\.\d+"',
        rf'\g<1>"{live_version}"',
        text,
        count=1,
        flags=re.MULTILINE,
    )


def sync_docs_release_md(text: str, *, live_version: str) -> str:
    """Update live release tag & registry channel status rows in docs/release.md."""
    live_tag = f"v{live_version}"
    next_tag = next_patch_tag(live_version)

    out = text
    # 1. latest live tag link
    out = re.sub(
        r"latest live tag \[`v\d+\.\d+\.\d+`\]\(https://github\.com/modootoday/arks/releases/tag/v\d+\.\d+\.\d+\)",
        f"latest live tag [`{live_tag}`](https://github.com/modootoday/arks/releases/tag/{live_tag})",
        out,
    )
    # 2. example next tag references
    out = re.sub(
        r"\(for example `v\d+\.\d+\.\d+`\)",
        f"(for example `{next_tag}`)",
        out,
    )
    # 3. 1.x GA LTS range in active release lines table
    out = re.sub(
        r"\(`v1\.0\.0`–`v1\.\d+\.\d+`, planned EOL",
        f"(`v1.0.0`–`{live_tag}`, planned EOL",
        out,
    )
    # 4. GitHub Releases live row
    out = re.sub(
        r"\*\*Live \(\[`v\d+\.\d+\.\d+`\]\(https://github\.com/modootoday/arks/releases/tag/v\d+\.\d+\.\d+\)([^)]*)\)\*\*",
        f"**Live ([`{live_tag}`](https://github.com/modootoday/arks/releases/tag/{live_tag})\\1)**",
        out,
    )
    # 5. Homebrew / Scoop live rows
    out = re.sub(
        r"(\|\s*\*\*Homebrew Tap\*\*.*?\| \*\*Live \()`\d+\.\d+\.\d+`(\)\*\*)",
        rf"\g<1>`{live_version}`\g<2>",
        out,
    )
    out = re.sub(
        r"(\|\s*\*\*Scoop Bucket\*\*.*?\| \*\*Live \()`\d+\.\d+\.\d+`(\)\*\*)",
        rf"\g<1>`{live_version}`\g<2>",
        out,
    )
    # 6. GHCR Container row
    out = re.sub(
        r"(\|\s*\*\*GHCR Container\*\*.*?\| \*\*Live \()`v\d+\.\d+\.\d+`(\)\*\*)",
        rf"\g<1>`{live_tag}`\g<2>",
        out,
    )
    # 7. OIDC rows (crates.io, PyPI, npm, RubyGems)
    out = re.sub(
        r"(\*\*OIDC live \()`\d+\.\d+\.\d+`((?:, [^)]*)?\)\*\*)",
        rf"\g<1>`{live_version}`\g<2>",
        out,
    )
    return out


def discover_source_sections(
    *,
    tags: list[str],
    source_ref: str | None,
    cwd: pathlib.Path = REPO_ROOT,
) -> dict[str, str]:
    """Read and validate requested `## [X.Y.Z]` sections from git refs."""
    ext = _load_extractor()
    incoming: dict[str, str] = {}
    cached_ref_sections: dict[str, dict[str, dict[str, Any]]] = {}

    for raw_tag in tags:
        norm_tag, norm_ver = ext.normalize_tag_and_version(tag=raw_tag)
        ref = source_ref or norm_tag
        if ref not in cached_ref_sections:
            cl_text = run_git(["show", f"{ref}:CHANGELOG.md"], cwd=cwd)
            parsed = ext.parse_changelog_sections(cl_text)
            cached_ref_sections[ref] = {
                s["version"]: s for s in parsed if s["version"].lower() != "unreleased"
            }
        sec = cached_ref_sections[ref].get(norm_ver)
        if sec is None:
            raise ValueError(f"ref {ref!r} CHANGELOG.md does not contain section [{norm_ver}]")
        errs = ext.validate_section(sec)
        if errs:
            raise ValueError(f"invalid CHANGELOG section [{norm_ver}] in {ref!r}: {'; '.join(errs)}")
        incoming[norm_ver] = sec["raw"]
    return incoming


def discover_missing_tags(
    *,
    target_changelog_text: str,
    source_ref: str | None = None,
    cwd: pathlib.Path = REPO_ROOT,
) -> list[str]:
    """Find `v1.*` git tags (>= v1.0.0) missing from `target_changelog_text`."""
    ext = _load_extractor()
    existing = {
        s["version"]
        for s in ext.parse_changelog_sections(target_changelog_text)
        if s["version"].lower() != "unreleased"
    }
    raw_tags = run_git(["tag", "--list", "v*"], cwd=cwd).splitlines()
    missing: list[tuple[tuple[int, int, int, int, str], str]] = []
    min_key = ext.semver_sort_key("1.0.0")
    for raw in raw_tags:
        t = raw.strip()
        if not t.startswith("v"):
            continue
        ver = t[1:]
        if not ext.SEMVER_RE.match(ver):
            continue
        key = ext.semver_sort_key(ver)
        if key < min_key or ver in existing:
            continue
        # Only include tags whose source ref actually has a valid CHANGELOG section
        ref = source_ref or t
        try:
            cl_text = run_git(["show", f"{ref}:CHANGELOG.md"], cwd=cwd)
            secs = {s["version"]: s for s in ext.parse_changelog_sections(cl_text)}
            if ver in secs and not ext.validate_section(secs[ver]):
                missing.append((key, t))
        except subprocess.CalledProcessError:
            continue
    missing.sort(key=lambda item: item[0])
    return [t for _, t in missing]


def apply_sync(
    *,
    repo_root: pathlib.Path,
    incoming_sections: dict[str, str],
    live_version: str | None,
    check_only: bool = False,
) -> dict[str, Any]:
    """Apply deterministic ledger + public-surface updates under `repo_root`."""
    ext = _load_extractor()
    changed_files: list[str] = []

    changelog_path = repo_root / "CHANGELOG.md"
    old_changelog = changelog_path.read_text(encoding="utf-8")
    new_changelog, inserted, updated = merge_changelog_sections(old_changelog, incoming_sections)
    if new_changelog != old_changelog:
        changed_files.append("CHANGELOG.md")
        if not check_only:
            changelog_path.write_text(new_changelog, encoding="utf-8")

    # Determine effective live version for SECURITY.md / docs/index.md / docs/release.md
    effective_live = live_version
    if effective_live is None:
        effective_live = ext.find_latest_released_version(new_changelog)
    else:
        _, effective_live = ext.normalize_tag_and_version(version=effective_live)

    # Update SECURITY.md, docs/index.md, docs/release.md if present
    transforms = [
        ("SECURITY.md", lambda t: sync_security_md(t, live_version=effective_live)),
        ("docs/index.md", lambda t: sync_docs_index_md(t, live_version=effective_live)),
        ("docs/release.md", lambda t: sync_docs_release_md(t, live_version=effective_live)),
    ]
    for rel, fn in transforms:
        fp = repo_root / rel
        if not fp.is_file():
            continue
        old_txt = fp.read_text(encoding="utf-8")
        new_txt = fn(old_txt)
        if new_txt != old_txt:
            changed_files.append(rel)
            if not check_only:
                fp.write_text(new_txt, encoding="utf-8")

    return {
        "changed": len(changed_files) > 0,
        "changed_files": changed_files,
        "inserted_versions": inserted,
        "updated_versions": updated,
        "live_version": effective_live,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Deterministically sync shipped release CHANGELOG and public-surface versions into main"
    )
    parser.add_argument("--tag", action="append", default=[], help="Release tag to sync (repeatable)")
    parser.add_argument("--tags", default="", help="Comma-separated list of release tags to sync")
    parser.add_argument(
        "--all-missing",
        action="store_true",
        help="Auto-discover all git v* tags (>= v1.0.0) missing from CHANGELOG.md",
    )
    parser.add_argument(
        "--source-ref",
        default=None,
        help="Optional git ref (e.g. origin/v1.0) to read CHANGELOG sections from instead of individual tags",
    )
    parser.add_argument(
        "--live-tag",
        default=None,
        help="Explicit latest live published tag for SECURITY.md / docs/index.md / docs/release.md",
    )
    parser.add_argument("--repo-root", default=str(REPO_ROOT))
    parser.add_argument(
        "--check",
        action="store_true",
        help="Check mode: do not modify files; exit 1 if changes would be written",
    )
    parser.add_argument("--json", action="store_true", help="Print JSON summary")
    args = parser.parse_args(argv)

    repo_root = pathlib.Path(args.repo_root).resolve()
    tags: list[str] = list(args.tag)
    if args.tags:
        tags.extend([t.strip() for t in args.tags.split(",") if t.strip()])
    if args.all_missing:
        cl_text = (repo_root / "CHANGELOG.md").read_text(encoding="utf-8")
        tags.extend(discover_missing_tags(target_changelog_text=cl_text, source_ref=args.source_ref, cwd=repo_root))

    # Deduplicate preserving order
    seen: set[str] = set()
    uniq_tags: list[str] = []
    for t in tags:
        if t not in seen:
            seen.add(t)
            uniq_tags.append(t)

    if not uniq_tags and not args.live_tag:
        print("ERROR: specify --tag, --tags, --all-missing, or --live-tag", file=sys.stderr)
        return 2

    try:
        incoming = discover_source_sections(tags=uniq_tags, source_ref=args.source_ref, cwd=repo_root) if uniq_tags else {}
        live_ver: str | None = None
        if args.live_tag:
            ext = _load_extractor()
            _, live_ver = ext.normalize_tag_and_version(tag=args.live_tag)
        result = apply_sync(
            repo_root=repo_root,
            incoming_sections=incoming,
            live_version=live_ver,
            check_only=args.check,
        )
    except (ValueError, subprocess.CalledProcessError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    if args.json:
        print(json.dumps(result, indent=2))
    else:
        mode = "CHECK" if args.check else "SYNC"
        print(
            f"{mode}: changed={result['changed']} live={result['live_version']} "
            f"inserted={result['inserted_versions']} updated={result['updated_versions']} "
            f"files={result['changed_files']}"
        )

    if args.check and result["changed"]:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
