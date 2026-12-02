#!/usr/bin/env python3
"""Pure-Python Debian (.deb) binary package builder for arks.

Writes a standards-compliant `!<arch>\\n` Debian binary package containing
`debian-binary`, `control.tar.gz`, and `data.tar.gz` installing `/usr/bin/arks`
and `/usr/share/doc/arks/copyright` with zero `dpkg-deb` dependency.

Zero external Python dependencies (stdlib only).
Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import math
import re
import tarfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SUPPORTED_ARCHES = ("amd64", "arm64")
DETERMINISTIC_MTIME = 1735689600  # 2025-01-01T00:00:00Z


def read_workspace_version() -> str:
    cargo_toml = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', cargo_toml, re.MULTILINE)
    if not match:
        raise SystemExit("FAIL: unable to read workspace version from Cargo.toml")
    return match.group(1)


def build_copyright_bytes() -> bytes:
    lines = [
        "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/",
        "Upstream-Name: arks",
        "Source: https://github.com/modootoday/arks",
        "",
        "Files: *",
        "Copyright: modootoday arks contributors",
        "License: Apache-2.0 or MIT",
        "",
        "License: Apache-2.0",
        " Licensed under the Apache License, Version 2.0 (the \"License\");",
        " you may not use this file except in compliance with the License.",
        " You may obtain a copy of the License at:",
        "  https://www.apache.org/licenses/LICENSE-2.0",
        " On Debian systems, the complete text of the Apache License 2.0",
        " can be found in /usr/share/common-licenses/Apache-2.0.",
        "",
        "License: MIT",
        " Permission is hereby granted, free of charge, to any person obtaining a copy",
        " of this software and associated documentation files (the \"Software\"), to deal",
        " in the Software without restriction, including without limitation the rights",
        " to use, copy, modify, merge, publish, distribute, sublicense, and/or sell",
        " copies of the Software, subject to the MIT license conditions.",
        " See https://opensource.org/licenses/MIT for full license text.",
        "",
    ]
    return "\n".join(lines).encode("utf-8")


def build_control_bytes(version: str, arch: str, installed_kib: int) -> bytes:
    lines = [
        "Package: arks",
        f"Version: {version}",
        "Section: vcs",
        "Priority: optional",
        f"Architecture: {arch}",
        f"Installed-Size: {installed_kib}",
        "Maintainer: modootoday arks maintainers",
        "Homepage: https://arks.build/",
        "Description: Native Rust Git-compatible CLI, daemon, forge client, and server",
        " arks for Git is a single-binary native Rust Git-compatible CLI, daemon,",
        " independent forge client, and self-hosted Git server built for",
        " multi-session revision contention.",
        "",
    ]
    return "\n".join(lines).encode("utf-8")


def _build_tar_gz(entries: list[tuple[str, bytes | None, int]]) -> bytes:
    """Create a deterministic gzipped tar archive.

    Each entry is `(arcname, payload_or_None_for_dir, mode)`.
    """
    tar_buf = io.BytesIO()
    with tarfile.open(fileobj=tar_buf, mode="w", format=tarfile.GNU_FORMAT) as tf:
        for arcname, payload, mode in entries:
            ti = tarfile.TarInfo(name=arcname)
            ti.uid = 0
            ti.gid = 0
            ti.uname = "root"
            ti.gname = "root"
            ti.mtime = DETERMINISTIC_MTIME
            ti.mode = mode
            if payload is None:
                ti.type = tarfile.DIRTYPE
                ti.size = 0
                tf.addfile(ti)
            else:
                ti.type = tarfile.REGTYPE
                ti.size = len(payload)
                tf.addfile(ti, io.BytesIO(payload))

    gz_buf = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=gz_buf, mtime=0) as gz:
        gz.write(tar_buf.getvalue())
    return gz_buf.getvalue()


def _ar_member(name: str, payload: bytes) -> bytes:
    """Encode a single GNU/BSD `ar` archive member with 60-byte ASCII header."""
    if len(name) > 16:
        raise ValueError(f"ar member name exceeds 16 bytes: {name}")
    header = (
        f"{name:<16}"
        f"{DETERMINISTIC_MTIME:<12d}"
        f"{0:<6d}"
        f"{0:<6d}"
        f"{'100644':<8}"
        f"{len(payload):<10d}"
        "`\n"
    ).encode("ascii")
    if len(header) != 60:
        raise AssertionError(f"expected 60-byte ar header, got {len(header)}")
    pad = b"\n" if len(payload) % 2 == 1 else b""
    return header + payload + pad


def build_deb(version: str, arch: str, binary_path: Path, out_path: Path) -> Path:
    if arch not in SUPPORTED_ARCHES:
        raise ValueError(f"unsupported Debian arch '{arch}' (expected one of {SUPPORTED_ARCHES})")
    if not binary_path.is_file():
        raise FileNotFoundError(f"binary not found: {binary_path}")

    binary_bytes = binary_path.read_bytes()
    copyright_bytes = build_copyright_bytes()

    installed_bytes = len(binary_bytes) + len(copyright_bytes)
    installed_kib = max(1, math.ceil(installed_bytes / 1024))

    control_bytes = build_control_bytes(version=version, arch=arch, installed_kib=installed_kib)
    md5sums_lines = [
        f"{hashlib.md5(binary_bytes).hexdigest()}  usr/bin/arks",
        f"{hashlib.md5(copyright_bytes).hexdigest()}  usr/share/doc/arks/copyright",
        "",
    ]
    md5sums_bytes = "\n".join(md5sums_lines).encode("utf-8")

    control_tar_gz = _build_tar_gz(
        [
            ("./", None, 0o755),
            ("./control", control_bytes, 0o644),
            ("./md5sums", md5sums_bytes, 0o644),
        ]
    )

    data_tar_gz = _build_tar_gz(
        [
            ("./", None, 0o755),
            ("./usr/", None, 0o755),
            ("./usr/bin/", None, 0o755),
            ("./usr/bin/arks", binary_bytes, 0o755),
            ("./usr/share/", None, 0o755),
            ("./usr/share/doc/", None, 0o755),
            ("./usr/share/doc/arks/", None, 0o755),
            ("./usr/share/doc/arks/copyright", copyright_bytes, 0o644),
        ]
    )

    debian_binary = b"2.0\n"
    deb_payload = (
        b"!<arch>\n"
        + _ar_member("debian-binary", debian_binary)
        + _ar_member("control.tar.gz", control_tar_gz)
        + _ar_member("data.tar.gz", data_tar_gz)
    )

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(deb_payload)
    return out_path


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build a Debian .deb package for arks in pure Python")
    parser.add_argument("--version", default=None, help="Package version (default: workspace Cargo.toml)")
    parser.add_argument(
        "--arch",
        choices=SUPPORTED_ARCHES,
        required=True,
        help="Debian target architecture (amd64 or arm64)",
    )
    parser.add_argument("--binary", type=Path, required=True, help="Path to prebuilt Linux arks binary")
    parser.add_argument("--out", type=Path, required=True, help="Output path for the .deb archive")
    args = parser.parse_args(argv)

    version = args.version or read_workspace_version()
    out_file = build_deb(version=version, arch=args.arch, binary_path=args.binary, out_path=args.out)
    print(f"built {out_file} (version={version}, arch={args.arch}, size={out_file.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
