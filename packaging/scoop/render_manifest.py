#!/usr/bin/env python3
"""Render Scoop bucket/arks.json manifest from release SHA256SUMS.

Produces a deterministic Scoop manifest for `modootoday/scoop-bucket` that
downloads checksummed GitHub Release Windows zip archives without claiming
Windows Authenticode code signing.

Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md
"""

from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
REPO = "modootoday/arks"


def read_workspace_version() -> str:
    cargo_toml = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', cargo_toml, re.MULTILINE)
    if not match:
        raise SystemExit("FAIL: unable to read workspace version from Cargo.toml")
    return match.group(1)


def parse_checksums(path: Path) -> dict[str, str]:
    sums: dict[str, str] = {}
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line:
            continue
        match = re.match(r"^([0-9a-fA-F]{64})\s+\*?(.+)$", line)
        if match:
            sums[match.group(2).strip()] = match.group(1).lower()
    return sums


def render_manifest(tag: str, version: str, sums: dict[str, str]) -> dict:
    base = f"https://github.com/{REPO}/releases/download/{tag}"
    win_x64 = sums.get("arks-x86_64-pc-windows-msvc.zip")
    win_arm64 = sums.get("arks-aarch64-pc-windows-msvc.zip")

    if not win_x64 and not win_arm64:
        raise SystemExit("FAIL: SHA256SUMS contains no Windows release archives for Scoop")

    architecture: dict[str, dict] = {}
    autoupdate_arch: dict[str, dict] = {}

    if win_x64:
        architecture["64bit"] = {
            "url": f"{base}/arks-x86_64-pc-windows-msvc.zip",
            "hash": win_x64,
            "extract_dir": "arks-x86_64-pc-windows-msvc",
        }
        autoupdate_arch["64bit"] = {
            "url": f"https://github.com/{REPO}/releases/download/v$version/arks-x86_64-pc-windows-msvc.zip",
            "hash": {
                "url": f"https://github.com/{REPO}/releases/download/v$version/SHA256SUMS",
            },
            "extract_dir": "arks-x86_64-pc-windows-msvc",
        }

    if win_arm64:
        architecture["arm64"] = {
            "url": f"{base}/arks-aarch64-pc-windows-msvc.zip",
            "hash": win_arm64,
            "extract_dir": "arks-aarch64-pc-windows-msvc",
        }
        autoupdate_arch["arm64"] = {
            "url": f"https://github.com/{REPO}/releases/download/v$version/arks-aarch64-pc-windows-msvc.zip",
            "hash": {
                "url": f"https://github.com/{REPO}/releases/download/v$version/SHA256SUMS",
            },
            "extract_dir": "arks-aarch64-pc-windows-msvc",
        }

    return {
        "version": version,
        "description": "Native Rust Git-compatible revision CLI, daemon, forge client, and self-hosted server",
        "homepage": "https://modootoday.github.io/arks/",
        "license": "Apache-2.0 OR MIT",
        "architecture": architecture,
        "bin": "arks.exe",
        "checkver": {
            "github": f"https://github.com/{REPO}",
        },
        "autoupdate": {
            "architecture": autoupdate_arch,
        },
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Render Scoop bucket/arks.json from SHA256SUMS")
    parser.add_argument("--tag", default=None, help="GitHub release tag (default: v<workspace-version>)")
    parser.add_argument("--version", default=None, help="Manifest version (default: tag without leading v)")
    parser.add_argument("--checksums", type=Path, required=True, help="Path to SHA256SUMS file")
    parser.add_argument("--out", type=Path, required=True, help="Destination path for arks.json")
    args = parser.parse_args()

    ws_version = read_workspace_version()
    tag = args.tag or f"v{ws_version}"
    version = args.version or tag.lstrip("v")
    sums = parse_checksums(args.checksums)
    manifest = render_manifest(tag=tag, version=version, sums=sums)

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"rendered {args.out} (tag={tag}, version={version}, archs={list(manifest['architecture'].keys())})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
