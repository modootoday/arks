#!/usr/bin/env python3
"""Render Arch Linux AUR PKGBUILD and .SRCINFO recipes for `arks-bin`.

Produces deterministic checksummed AUR recipes referencing the official GitHub
Release Linux tarballs (`x86_64` and `aarch64`). Emitted as release assets;
does not push to aur.archlinux.org automatically (requires owner SSH push).

Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md
"""

from __future__ import annotations

import argparse
import re
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
REPO = "modootoday/arks"
PKGDESC = "Native Rust Git-compatible revision CLI, daemon, forge client, and self-hosted server"
HOMEPAGE = "https://modootoday.github.io/arks/"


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


def render_aur(tag: str, version: str, sums: dict[str, str]) -> tuple[str, str]:
    base = f"https://github.com/{REPO}/releases/download/{tag}"
    lin_x64 = sums.get("arks-x86_64-unknown-linux-gnu.tar.gz")
    lin_arm = sums.get("arks-aarch64-unknown-linux-gnu.tar.gz")

    if not lin_x64 and not lin_arm:
        raise SystemExit("FAIL: SHA256SUMS contains no Linux glibc release archives for AUR")

    archs: list[str] = []
    if lin_x64:
        archs.append("x86_64")
    if lin_arm:
        archs.append("aarch64")

    arch_decl = " ".join(f"'{a}'" for a in archs)
    pkgbuild_lines = [
        "# Maintainer: Choi Won <1237913+myso-kr@users.noreply.github.com>",
        "pkgname=arks-bin",
        f"pkgver={version}",
        "pkgrel=1",
        f"pkgdesc='{PKGDESC}'",
        f"arch=({arch_decl})",
        f"url='{HOMEPAGE}'",
        "license=('Apache-2.0' 'MIT')",
        "depends=('glibc' 'gcc-libs')",
        "provides=('arks')",
        "conflicts=('arks')",
        "options=('!strip')",
    ]

    if lin_x64:
        pkgbuild_lines.append(
            f'source_x86_64=("arks-${{pkgver}}-x86_64.tar.gz::{base}/arks-x86_64-unknown-linux-gnu.tar.gz")'
        )
        pkgbuild_lines.append(f"sha256sums_x86_64=('{lin_x64}')")
    if lin_arm:
        pkgbuild_lines.append(
            f'source_aarch64=("arks-${{pkgver}}-aarch64.tar.gz::{base}/arks-aarch64-unknown-linux-gnu.tar.gz")'
        )
        pkgbuild_lines.append(f"sha256sums_aarch64=('{lin_arm}')")

    pkgbuild_lines.extend(
        [
            "",
            "package() {",
            '  local _triple="${CARCH}-unknown-linux-gnu"',
            '  local _dir="${srcdir}/arks-${_triple}"',
            '  install -Dm755 "${_dir}/arks" "${pkgdir}/usr/bin/arks"',
            '  install -Dm644 "${_dir}/LICENSE" "${pkgdir}/usr/share/licenses/${pkgname}/LICENSE"',
            '  install -Dm644 "${_dir}/LICENSE-APACHE" "${pkgdir}/usr/share/licenses/${pkgname}/LICENSE-APACHE"',
            '  install -Dm644 "${_dir}/LICENSE-MIT" "${pkgdir}/usr/share/licenses/${pkgname}/LICENSE-MIT"',
            '  install -Dm644 "${_dir}/README.md" "${pkgdir}/usr/share/doc/${pkgname}/README.md"',
            "}",
            "",
        ]
    )

    srcinfo_lines = [
        "pkgbase = arks-bin",
        f"\tpkgdesc = {PKGDESC}",
        f"\tpkgver = {version}",
        "\tpkgrel = 1",
        f"\turl = {HOMEPAGE}",
    ]
    for a in archs:
        srcinfo_lines.append(f"\tarch = {a}")
    srcinfo_lines.extend(
        [
            "\tlicense = Apache-2.0",
            "\tlicense = MIT",
            "\tdepends = glibc",
            "\tdepends = gcc-libs",
            "\tprovides = arks",
            "\tconflicts = arks",
            "\toptions = !strip",
        ]
    )
    if lin_x64:
        srcinfo_lines.append(
            f"\tsource_x86_64 = arks-{version}-x86_64.tar.gz::{base}/arks-x86_64-unknown-linux-gnu.tar.gz"
        )
        srcinfo_lines.append(f"\tsha256sums_x86_64 = {lin_x64}")
    if lin_arm:
        srcinfo_lines.append(
            f"\tsource_aarch64 = arks-{version}-aarch64.tar.gz::{base}/arks-aarch64-unknown-linux-gnu.tar.gz"
        )
        srcinfo_lines.append(f"\tsha256sums_aarch64 = {lin_arm}")
    srcinfo_lines.extend(["", "pkgname = arks-bin", ""])

    return "\n".join(pkgbuild_lines), "\n".join(srcinfo_lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Render Arch Linux AUR PKGBUILD and .SRCINFO from SHA256SUMS")
    parser.add_argument("--tag", default=None, help="GitHub release tag (default: v<workspace-version>)")
    parser.add_argument("--version", default=None, help="Package version (default: tag without leading v)")
    parser.add_argument("--checksums", type=Path, required=True, help="Path to SHA256SUMS file")
    parser.add_argument("--out-pkgbuild", type=Path, required=True, help="Destination path for PKGBUILD")
    parser.add_argument("--out-srcinfo", type=Path, required=True, help="Destination path for .SRCINFO")
    args = parser.parse_args()

    ws_version = read_workspace_version()
    tag = args.tag or f"v{ws_version}"
    version = args.version or tag.lstrip("v")
    sums = parse_checksums(args.checksums)
    pkgbuild, srcinfo = render_aur(tag=tag, version=version, sums=sums)

    args.out_pkgbuild.parent.mkdir(parents=True, exist_ok=True)
    args.out_pkgbuild.write_text(pkgbuild, encoding="utf-8")
    args.out_srcinfo.parent.mkdir(parents=True, exist_ok=True)
    args.out_srcinfo.write_text(srcinfo, encoding="utf-8")
    print(f"rendered {args.out_pkgbuild} and {args.out_srcinfo} (tag={tag}, version={version})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
