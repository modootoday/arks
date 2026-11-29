#!/usr/bin/env python3
"""Render Homebrew Formula/arks.rb from release SHA256SUMS.

Produces a deterministic Homebrew formula for `modootoday/homebrew-tap` that
downloads checksummed GitHub Release tarballs without claiming Apple Developer
ID notarization.

Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md
"""

from __future__ import annotations

import argparse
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


def render_formula(tag: str, version: str, sums: dict[str, str]) -> str:
    base = f"https://github.com/{REPO}/releases/download/{tag}"
    mac_arm = sums.get("arks-aarch64-apple-darwin.tar.gz")
    mac_x64 = sums.get("arks-x86_64-apple-darwin.tar.gz")
    lin_x64 = sums.get("arks-x86_64-unknown-linux-gnu.tar.gz")
    lin_arm = sums.get("arks-aarch64-unknown-linux-gnu.tar.gz")

    if not mac_arm and not mac_x64 and not lin_x64 and not lin_arm:
        raise SystemExit("FAIL: SHA256SUMS contains no Unix release archives for Homebrew")

    lines = [
        "class Arks < Formula",
        '  desc "Native Rust Git-compatible revision CLI, daemon, forge client, and self-hosted server"',
        '  homepage "https://modootoday.github.io/arks/"',
        f'  version "{version}"',
        '  license any_of: ["Apache-2.0", "MIT"]',
        "",
    ]

    if mac_arm or mac_x64:
        lines.append("  on_macos do")
        if mac_arm:
            lines.extend(
                [
                    "    on_arm do",
                    f'      url "{base}/arks-aarch64-apple-darwin.tar.gz"',
                    f'      sha256 "{mac_arm}"',
                    "    end",
                ]
            )
        if mac_x64:
            lines.extend(
                [
                    "    on_intel do",
                    f'      url "{base}/arks-x86_64-apple-darwin.tar.gz"',
                    f'      sha256 "{mac_x64}"',
                    "    end",
                ]
            )
        lines.extend(["  end", ""])

    if lin_x64 or lin_arm:
        lines.append("  on_linux do")
        if lin_x64:
            lines.extend(
                [
                    "    on_intel do",
                    f'      url "{base}/arks-x86_64-unknown-linux-gnu.tar.gz"',
                    f'      sha256 "{lin_x64}"',
                    "    end",
                ]
            )
        if lin_arm:
            lines.extend(
                [
                    "    on_arm do",
                    f'      url "{base}/arks-aarch64-unknown-linux-gnu.tar.gz"',
                    f'      sha256 "{lin_arm}"',
                    "    end",
                ]
            )
        lines.extend(["  end", ""])

    lines.extend(
        [
            "  def install",
            '    bin.install "arks"',
            '    doc.install "README.md", "LICENSE", "LICENSE-APACHE", "LICENSE-MIT"',
            "  end",
            "",
            "  test do",
            '    assert_match "arks version #{version}", shell_output("#{bin}/arks --version")',
            "  end",
            "end",
            "",
        ]
    )
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Render Homebrew Formula/arks.rb from SHA256SUMS")
    parser.add_argument("--tag", default=None, help="GitHub release tag (default: v<workspace-version>)")
    parser.add_argument("--version", default=None, help="Formula version (default: tag without leading v)")
    parser.add_argument("--checksums", type=Path, required=True, help="Path to SHA256SUMS file")
    parser.add_argument("--out", type=Path, required=True, help="Destination path for arks.rb")
    args = parser.parse_args()

    ws_version = read_workspace_version()
    tag = args.tag or f"v{ws_version}"
    version = args.version or tag.lstrip("v")
    sums = parse_checksums(args.checksums)
    rendered = render_formula(tag=tag, version=version, sums=sums)

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(rendered, encoding="utf-8")
    print(f"rendered {args.out} (tag={tag}, version={version})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
