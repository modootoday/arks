#!/usr/bin/env python3
"""Fail-closed GitHub Release notes extractor from CHANGELOG.md.

Parses the Keep-a-Changelog section `## [<version>]` from `CHANGELOG.md`,
rejects missing/empty/placeholder/non-English sections, and renders structured
GitHub Release notes with a standardized Supply Chain & Distribution block.

Cite:
  .spec/sot/external-distribution-and-registry-publishing.sot.md (§5.2)
  .spec/sot/multi-line-maintenance-and-session-topology.sot.md (§3.3)
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]
DEFAULT_CHANGELOG = REPO_ROOT / "CHANGELOG.md"
DEFAULT_REPO = "modootoday/arks"

SECTION_HEADING_RE = re.compile(
    r"^##\s+\[(?P<version>[^\]]+)\](?:\s*-\s*(?P<date>\d{4}-\d{2}-\d{2}))?\s*$"
)
SEMVER_RE = re.compile(
    r"^(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)"
    r"(?:-(?P<pre>[0-9A-Za-z.-]+))?(?:\+(?P<build>[0-9A-Za-z.-]+))?$"
)
HANGUL_RE = re.compile(r"[\uAC00-\uD7A3\u1100-\u11FF\u3130-\u318F]")
PLACEHOLDER_RE = re.compile(
    r"(?:\bTBD\b|\bTODO\b|\bFIXME\b|\bXXX\b|<placeholder>|<insert\b)",
    re.IGNORECASE,
)
BOILERPLATE_SIGNATURE = (
    "checksum-verified & attested GitHub Release assets "
    "(8 targets + CycloneDX 1.5 SBOM + Homebrew/Scoop/AUR recipes)"
)


def normalize_tag_and_version(
    *, tag: str | None = None, version: str | None = None
) -> tuple[str, str]:
    """Normalize a pair of (tag='vX.Y.Z', version='X.Y.Z')."""
    raw = (tag or version or "").strip()
    if not raw:
        raise ValueError("either --tag, --version, or --latest must be provided")
    ver = raw[1:] if raw.startswith("v") else raw
    if not SEMVER_RE.match(ver):
        raise ValueError(f"invalid SemVer release version: {raw!r}")
    return f"v{ver}", ver


def semver_sort_key(version: str) -> tuple[int, int, int, int, str]:
    """Return a sortable SemVer key where stable releases sort above prereleases."""
    m = SEMVER_RE.match(version.strip())
    if not m:
        return (-1, -1, -1, 0, version)
    major = int(m.group("major"))
    minor = int(m.group("minor"))
    patch = int(m.group("patch"))
    pre = m.group("pre")
    # Stable release (pre is None) sorts higher than prerelease
    return (major, minor, patch, 1 if pre is None else 0, pre or "")


def parse_changelog_sections(changelog_text: str) -> list[dict[str, Any]]:
    """Parse all `## [<version>]` sections in document order."""
    lines = changelog_text.splitlines()
    matches: list[tuple[int, str, str | None, str]] = []
    for idx, line in enumerate(lines):
        m = SECTION_HEADING_RE.match(line)
        if m:
            matches.append((idx, m.group("version").strip(), m.group("date"), line))

    sections: list[dict[str, Any]] = []
    for pos, (start_idx, ver, date_str, heading_line) in enumerate(matches):
        end_idx = matches[pos + 1][0] if pos + 1 < len(matches) else len(lines)
        body_lines = lines[start_idx + 1 : end_idx]
        body = "\n".join(body_lines).strip()
        raw_section = "\n".join(lines[start_idx:end_idx]).strip()
        sections.append(
            {
                "version": ver,
                "date": date_str,
                "heading": heading_line,
                "body": body,
                "raw": raw_section,
                "start_line": start_idx + 1,
                "end_line": end_idx,
            }
        )
    return sections


def find_latest_released_version(changelog_text: str) -> str:
    """Return the first non-Unreleased SemVer version heading in CHANGELOG.md."""
    for sec in parse_changelog_sections(changelog_text):
        ver = sec["version"]
        if ver.lower() == "unreleased":
            continue
        if SEMVER_RE.match(ver):
            return ver
    raise ValueError("no released SemVer section found in CHANGELOG.md")


def is_boilerplate_release_notes(body: str) -> bool:
    """Detect the legacy hardcoded 1-line boilerplate GitHub Release stub."""
    stripped = (body or "").strip()
    if not stripped:
        return True
    non_empty_lines = [ln for ln in stripped.splitlines() if ln.strip()]
    if BOILERPLATE_SIGNATURE in stripped and len(non_empty_lines) <= 3:
        return True
    if "### " not in stripped and len(non_empty_lines) <= 2 and "External registry publishes" in stripped:
        return True
    return False


def validate_section(section: dict[str, Any]) -> list[str]:
    """Validate a parsed CHANGELOG.md section fail-closed."""
    errors: list[str] = []
    ver = section["version"]
    body = section["body"]
    if not body:
        errors.append(f"CHANGELOG.md section [{ver}] is empty")
        return errors

    compact_len = len(re.sub(r"\s+", "", body))
    if compact_len < 40:
        errors.append(
            f"CHANGELOG.md section [{ver}] body is too short ({compact_len} non-whitespace chars; min 40)"
        )
    if PLACEHOLDER_RE.search(body):
        errors.append(f"CHANGELOG.md section [{ver}] contains unresolved placeholder markers")
    if HANGUL_RE.search(body) or HANGUL_RE.search(section["heading"]):
        errors.append(f"CHANGELOG.md section [{ver}] contains Hangul (rule 05-english-only)")
    if is_boilerplate_release_notes(body):
        errors.append(f"CHANGELOG.md section [{ver}] matches forbidden generic boilerplate")
    return errors


def detect_previous_tag(sections: list[dict[str, Any]], version: str) -> str | None:
    """Find the immediately preceding released version listed below `version`."""
    found = False
    for sec in sections:
        ver = sec["version"]
        if ver.lower() == "unreleased":
            continue
        if ver == version:
            found = True
            continue
        if found and SEMVER_RE.match(ver):
            return f"v{ver}"
    # Fallback: highest SemVer strictly less than target
    target_key = semver_sort_key(version)
    candidates = [
        sec["version"]
        for sec in sections
        if sec["version"].lower() != "unreleased"
        and SEMVER_RE.match(sec["version"])
        and semver_sort_key(sec["version"]) < target_key
    ]
    if not candidates:
        return None
    best = max(candidates, key=semver_sort_key)
    return f"v{best}"


def render_release_notes(
    changelog_text: str,
    *,
    tag: str | None = None,
    version: str | None = None,
    latest: bool = False,
    repo: str = DEFAULT_REPO,
    previous_tag: str | None = None,
    include_supply_chain: bool = True,
) -> tuple[str, dict[str, Any]]:
    """Extract, validate, and render GitHub Release notes from CHANGELOG.md."""
    if latest:
        target_ver = find_latest_released_version(changelog_text)
        norm_tag, norm_ver = normalize_tag_and_version(version=target_ver)
    else:
        norm_tag, norm_ver = normalize_tag_and_version(tag=tag, version=version)

    sections = parse_changelog_sections(changelog_text)
    matched = [s for s in sections if s["version"] == norm_ver]
    if not matched:
        available = [s["version"] for s in sections if s["version"].lower() != "unreleased"][:8]
        raise ValueError(
            f"CHANGELOG.md has no section for [{norm_ver}] (found: {', '.join(available) or 'none'})"
        )
    if len(matched) > 1:
        raise ValueError(f"CHANGELOG.md has duplicate sections for [{norm_ver}]")

    section = matched[0]
    errors = validate_section(section)
    if errors:
        raise ValueError("; ".join(errors))

    prev_tag = previous_tag or detect_previous_tag(sections, norm_ver)
    date_suffix = f" ({section['date']})" if section["date"] else ""

    parts: list[str] = [
        f"## arks {norm_tag}{date_suffix}",
        "",
        section["body"],
    ]

    if include_supply_chain:
        sc_lines = [
            "",
            "### Supply Chain & Distribution",
            "",
            (
                f"- **Binaries, SBOM & Recipes:** 8 universal targets "
                f"(Linux x86_64/arm64 gnu & musl, macOS arm64/x64, Windows x64/arm64), "
                f"`SHA256SUMS`, CycloneDX 1.5 SBOM (`arks-{norm_tag}-cyclonedx.sbom.json`, "
                f"zero `gix`, zero `celir`), Homebrew (`arks.rb`), Scoop (`arks.json`), "
                f"Arch AUR (`PKGBUILD`, `arks-bin.SRCINFO`), and GitHub Artifact Attestations "
                f"(`gh attestation verify <asset> --repo {repo}`)."
            ),
            (
                f"- **Container:** `docker pull ghcr.io/{repo}:{norm_ver}` "
                f"(`linux/amd64`, `linux/arm64`)."
            ),
            (
                "- **Public Registries (OIDC Trusted Publishing):** "
                "`crates.io` (`18` workspace crates), `PyPI` (`arks-cli`, `8` binary wheels), "
                "`npm` (`@modootoday/arks` + platform packages), `RubyGems` (`arks`, `7` platform gems)."
            ),
        ]
        if prev_tag:
            sc_lines.append(
                f"- **Full Changelog:** https://github.com/{repo}/compare/{prev_tag}...{norm_tag}"
            )
        parts.extend(sc_lines)

    rendered = "\n".join(parts).rstrip() + "\n"
    meta = {
        "tag": norm_tag,
        "version": norm_ver,
        "date": section["date"],
        "previous_tag": prev_tag,
        "body_chars": len(section["body"]),
        "rendered_chars": len(rendered),
    }
    return rendered, meta


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Extract and validate GitHub Release notes from CHANGELOG.md"
    )
    parser.add_argument("--tag", default=None, help="Release tag (e.g. v1.3.6)")
    parser.add_argument("--version", default=None, help="SemVer version (e.g. 1.3.6)")
    parser.add_argument(
        "--latest",
        action="store_true",
        help="Extract the latest released SemVer section from CHANGELOG.md",
    )
    parser.add_argument(
        "--changelog",
        default=str(DEFAULT_CHANGELOG),
        help="Path to CHANGELOG.md (default: repo root CHANGELOG.md)",
    )
    parser.add_argument("--repo", default=DEFAULT_REPO, help="GitHub owner/repo slug")
    parser.add_argument("--previous-tag", default=None, help="Explicit previous release tag for compare link")
    parser.add_argument("--out", default=None, help="Write rendered Markdown notes to file")
    parser.add_argument(
        "--no-supply-chain",
        action="store_true",
        help="Omit the Supply Chain & Distribution footer block",
    )
    parser.add_argument(
        "--validate-only",
        action="store_true",
        help="Validate section without printing Markdown notes (outputs JSON metadata)",
    )
    args = parser.parse_args(argv)

    changelog_path = pathlib.Path(args.changelog)
    if not changelog_path.is_file():
        print(f"ERROR: changelog file not found: {changelog_path}", file=sys.stderr)
        return 1

    text = changelog_path.read_text(encoding="utf-8")
    try:
        rendered, meta = render_release_notes(
            text,
            tag=args.tag,
            version=args.version,
            latest=args.latest,
            repo=args.repo,
            previous_tag=args.previous_tag,
            include_supply_chain=not args.no_supply_chain,
        )
    except ValueError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    if args.out:
        out_path = pathlib.Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(rendered, encoding="utf-8")

    if args.validate_only:
        print(json.dumps({"status": "ok", **meta}, indent=2))
    elif not args.out:
        sys.stdout.write(rendered)
    else:
        print(f"PASS: extracted release notes for {meta['tag']} -> {args.out} ({meta['rendered_chars']} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
