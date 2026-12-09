#!/usr/bin/env python3
"""Render the self-updater `manifest.json` asset for `arks update` (G70).

Pure-stdlib Python 3 script that reads `SHA256SUMS` produced by
`.github/workflows/release.yml` and renders a deterministic JSON manifest
matching `UpdateManifest` in `crates/arks/src/cmd/update_self.rs`.

Fails closed if any required universal target archive is missing from
`SHA256SUMS` or carries an invalid 64-hex SHA-256 checksum.

Cite:
  .spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md (§11 G70)
  crates/arks/src/cmd/update_self.rs (`UpdateManifest`)
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
DEFAULT_REPO = "modootoday/arks"
DEFAULT_MIN_GLIBC = "2.39"
DEFAULT_ATTESTATION_ASSET = "SHA256SUMS.dsse.json"
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")

TARGETS: dict[str, tuple[str, str]] = {
    "aarch64-apple-darwin": ("arks-aarch64-apple-darwin.tar.gz", "tar.gz"),
    "aarch64-pc-windows-msvc": ("arks-aarch64-pc-windows-msvc.zip", "zip"),
    "aarch64-unknown-linux-gnu": ("arks-aarch64-unknown-linux-gnu.tar.gz", "tar.gz"),
    "aarch64-unknown-linux-musl": ("arks-aarch64-unknown-linux-musl.tar.gz", "tar.gz"),
    "x86_64-apple-darwin": ("arks-x86_64-apple-darwin.tar.gz", "tar.gz"),
    "x86_64-pc-windows-msvc": ("arks-x86_64-pc-windows-msvc.zip", "zip"),
    "x86_64-unknown-linux-gnu": ("arks-x86_64-unknown-linux-gnu.tar.gz", "tar.gz"),
    "x86_64-unknown-linux-musl": ("arks-x86_64-unknown-linux-musl.tar.gz", "tar.gz"),
}


def read_workspace_version(repo_root: pathlib.Path = REPO_ROOT) -> str:
    cargo_toml = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', cargo_toml, re.MULTILINE)
    if not match:
        raise ValueError("unable to read workspace version from Cargo.toml")
    return match.group(1)


def parse_checksums(text: str) -> dict[str, str]:
    sums: dict[str, str] = {}
    for lineno, raw_line in enumerate(text.splitlines(), start=1):
        line = raw_line.strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) < 2:
            raise ValueError(f"malformed SHA256SUMS line {lineno}: {raw_line!r}")
        digest = parts[0].lower()
        filename = parts[-1].lstrip("*")
        if not SHA256_RE.match(digest):
            raise ValueError(f"invalid SHA-256 hex digest on line {lineno}: {parts[0]!r}")
        sums[filename] = digest
    return sums


def render_manifest(
    *,
    tag: str,
    checksums: dict[str, str],
    repo: str = DEFAULT_REPO,
    min_glibc: str | None = DEFAULT_MIN_GLIBC,
    attestation_asset: str = DEFAULT_ATTESTATION_ASSET,
) -> dict[str, Any]:
    clean_tag = tag.strip()
    if not clean_tag:
        raise ValueError("release tag must be non-empty")
    if not clean_tag.startswith("v"):
        clean_tag = f"v{clean_tag}"
    version = clean_tag[1:]
    base_url = f"https://github.com/{repo.strip('/')}/releases/download/{clean_tag}"

    missing: list[str] = []
    artifacts: dict[str, dict[str, str]] = {}
    for triple in sorted(TARGETS.keys()):
        filename, fmt = TARGETS[triple]
        if filename not in checksums:
            missing.append(filename)
            continue
        artifacts[triple] = {
            "url": f"{base_url}/{filename}",
            "filename": filename,
            "format": fmt,
        }

    if missing:
        raise ValueError(
            "SHA256SUMS missing required release archives: " + ", ".join(sorted(missing))
        )

    manifest: dict[str, Any] = {
        "version": version,
        "sha256sums_url": f"{base_url}/SHA256SUMS",
        "attestation_url": f"{base_url}/{attestation_asset}",
        "artifacts": artifacts,
    }
    if min_glibc:
        manifest["min_glibc"] = min_glibc
    return manifest


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Render arks update manifest.json from SHA256SUMS")
    parser.add_argument(
        "--tag",
        default=None,
        help="Release tag (e.g. v2.0.0 or v2.0.0-rc.1; defaults to v<Cargo.toml version>)",
    )
    parser.add_argument(
        "--checksums",
        type=pathlib.Path,
        required=True,
        help="Path to SHA256SUMS file containing all 8 target archive hashes",
    )
    parser.add_argument(
        "--repo",
        default=DEFAULT_REPO,
        help=f"GitHub repository slug (default: {DEFAULT_REPO})",
    )
    parser.add_argument(
        "--min-glibc",
        default=DEFAULT_MIN_GLIBC,
        help=f"Minimum Linux glibc version for GNU builds before musl fallback (default: {DEFAULT_MIN_GLIBC})",
    )
    parser.add_argument(
        "--attestation-asset",
        default=DEFAULT_ATTESTATION_ASSET,
        help=f"DSSE attestation asset filename in the release (default: {DEFAULT_ATTESTATION_ASSET})",
    )
    parser.add_argument("--out", type=pathlib.Path, required=True, help="Output manifest.json path")
    args = parser.parse_args(argv)

    tag = args.tag or f"v{read_workspace_version()}"
    checksums = parse_checksums(args.checksums.read_text(encoding="utf-8"))
    manifest = render_manifest(
        tag=tag,
        checksums=checksums,
        repo=args.repo,
        min_glibc=args.min_glibc or None,
        attestation_asset=args.attestation_asset,
    )

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(f"rendered {args.out} (version={manifest['version']}, targets={len(manifest['artifacts'])})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
