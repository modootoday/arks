#!/usr/bin/env python3
"""Render WinGet v1.6.0 manifest trio for `modootoday.arks`.

Generates deterministic multi-file WinGet v1.6.0 manifests:
  - `modootoday.arks.yaml` (version manifest)
  - `modootoday.arks.installer.yaml` (x64 + arm64 portable zip installers)
  - `modootoday.arks.locale.en-US.yaml` (defaultLocale metadata)

Offline renderer only; does not publish or submit pull requests to winget-pkgs.
Zero external Python dependencies (stdlib only).
Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md
"""

from __future__ import annotations

import argparse
import re
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
REPO = "modootoday/arks"
PACKAGE_ID = "modootoday.arks"
MANIFEST_VERSION = "1.6.0"
SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")


def read_workspace_version() -> str:
    cargo_toml = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', cargo_toml, re.MULTILINE)
    if not match:
        raise SystemExit("FAIL: unable to read workspace version from Cargo.toml")
    return match.group(1)


def normalize_sha256(value: str, label: str) -> str:
    cleaned = value.strip()
    if not SHA256_RE.fullmatch(cleaned):
        raise SystemExit(f"FAIL: invalid SHA256 for {label}: expected 64 hex chars")
    return cleaned.upper()


def render_version_manifest(version: str) -> str:
    lines = [
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.{MANIFEST_VERSION}.schema.json",
        "",
        f"PackageIdentifier: {PACKAGE_ID}",
        f"PackageVersion: {version}",
        "DefaultLocale: en-US",
        "ManifestType: version",
        f"ManifestVersion: {MANIFEST_VERSION}",
        "",
    ]
    return "\n".join(lines)


def render_installer_manifest(
    version: str,
    tag: str,
    sha256_x64: str,
    sha256_arm64: str,
) -> str:
    base = f"https://github.com/{REPO}/releases/download/{tag}"
    lines = [
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.{MANIFEST_VERSION}.schema.json",
        "",
        f"PackageIdentifier: {PACKAGE_ID}",
        f"PackageVersion: {version}",
        "InstallerLocale: en-US",
        "InstallerType: zip",
        "UpgradeBehavior: install",
        "Commands:",
        "  - arks",
        "Installers:",
        "  - Architecture: x64",
        f"    InstallerUrl: {base}/arks-x86_64-pc-windows-msvc.zip",
        f"    InstallerSha256: {sha256_x64}",
        "    NestedInstallerType: portable",
        "    NestedInstallerFiles:",
        "      - RelativeFilePath: arks-x86_64-pc-windows-msvc\\arks.exe",
        "        PortableCommandAlias: arks",
        "  - Architecture: arm64",
        f"    InstallerUrl: {base}/arks-aarch64-pc-windows-msvc.zip",
        f"    InstallerSha256: {sha256_arm64}",
        "    NestedInstallerType: portable",
        "    NestedInstallerFiles:",
        "      - RelativeFilePath: arks-aarch64-pc-windows-msvc\\arks.exe",
        "        PortableCommandAlias: arks",
        "ManifestType: installer",
        f"ManifestVersion: {MANIFEST_VERSION}",
        "",
    ]
    return "\n".join(lines)


def render_locale_manifest(version: str, tag: str) -> str:
    lines = [
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.{MANIFEST_VERSION}.schema.json",
        "",
        f"PackageIdentifier: {PACKAGE_ID}",
        f"PackageVersion: {version}",
        "PackageLocale: en-US",
        "Publisher: modootoday",
        "PublisherUrl: https://arks.build/",
        f"PublisherSupportUrl: https://github.com/{REPO}/issues",
        "PackageName: arks",
        "PackageUrl: https://arks.build/",
        "License: Apache-2.0 OR MIT",
        f"LicenseUrl: https://github.com/{REPO}/blob/main/LICENSE",
        "ShortDescription: Native Rust Git-compatible revision CLI, daemon, forge client, and self-hosted server.",
        "Description: >-",
        "  arks for Git is a single-binary native Rust Git-compatible CLI, daemon,",
        "  independent forge client, and self-hosted Git server built for multi-session",
        "  revision contention.",
        "Moniker: arks",
        "Tags:",
        "  - git",
        "  - vcs",
        "  - cli",
        "  - rust",
        "  - concurrency",
        f"ReleaseNotesUrl: https://github.com/{REPO}/releases/tag/{tag}",
        "ManifestType: defaultLocale",
        f"ManifestVersion: {MANIFEST_VERSION}",
        "",
    ]
    return "\n".join(lines)


def render_winget_manifests(
    *,
    version: str,
    sha256_x64: str,
    sha256_arm64: str,
    out_dir: Path,
    tag: str | None = None,
) -> dict[str, Path]:
    resolved_tag = tag or f"v{version}"
    norm_x64 = normalize_sha256(sha256_x64, "--sha256-x64")
    norm_arm64 = normalize_sha256(sha256_arm64, "--sha256-arm64")

    out_dir.mkdir(parents=True, exist_ok=True)
    outputs = {
        "version": out_dir / f"{PACKAGE_ID}.yaml",
        "installer": out_dir / f"{PACKAGE_ID}.installer.yaml",
        "locale": out_dir / f"{PACKAGE_ID}.locale.en-US.yaml",
    }
    outputs["version"].write_text(
        render_version_manifest(version), encoding="utf-8", newline="\n"
    )
    outputs["installer"].write_text(
        render_installer_manifest(version, resolved_tag, norm_x64, norm_arm64),
        encoding="utf-8",
        newline="\n",
    )
    outputs["locale"].write_text(
        render_locale_manifest(version, resolved_tag), encoding="utf-8", newline="\n"
    )
    return outputs


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Render WinGet v1.6.0 manifest trio for modootoday.arks")
    parser.add_argument("--version", default=None, help="Package version (default: workspace Cargo.toml)")
    parser.add_argument("--tag", default=None, help="GitHub release tag (default: v<version>)")
    parser.add_argument("--sha256-x64", required=True, help="64-hex SHA256 for Windows x64 zip archive")
    parser.add_argument("--sha256-arm64", required=True, help="64-hex SHA256 for Windows arm64 zip archive")
    parser.add_argument("--out-dir", type=Path, required=True, help="Destination directory for WinGet manifests")
    args = parser.parse_args(argv)

    version = args.version or read_workspace_version()
    files = render_winget_manifests(
        version=version,
        sha256_x64=args.sha256_x64,
        sha256_arm64=args.sha256_arm64,
        out_dir=args.out_dir,
        tag=args.tag,
    )
    print(
        f"rendered WinGet v{MANIFEST_VERSION} manifests in {args.out_dir} "
        f"(version={version}, files={[p.name for p in files.values()]})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
