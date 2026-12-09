#!/usr/bin/env python3
"""Audit Linux ELF binaries for GLIBC symbol version ceiling compliance.

Inspects a Linux ELF binary's dynamic symbol version requirements against a
configured maximum GLIBC version (default: 2.28 for manylinux_2_28 portability).
Uses `readelf` / `objdump` when present and falls back to a pure-Python ELF
section parser scanning `.dynstr` `GLIBC_X.Y` tokens when binutils are absent
or when auditing minimal synthetic ELF fixtures.

Zero external Python dependencies (stdlib only).
Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import struct
import subprocess
import sys
from pathlib import Path

GLIBC_TOKEN_RE = re.compile(r"GLIBC_(\d+(?:\.\d+)+)")
READELF_DYNSYM_RE = re.compile(r"([^\s@]+)@@?GLIBC_(\d+(?:\.\d+)+)")
OBJDUMP_SYM_RE = re.compile(r"\(GLIBC_(\d+(?:\.\d+)+)\)\s+(\S+)")

ELF_MAGIC = b"\x7fELF"
SHT_STRTAB = 3


def parse_glibc_version(version_str: str) -> tuple[int, ...]:
    """Normalize a GLIBC version string (e.g. '2.28' or '2.2.5') into a 3+ tuple."""
    parts = [int(p) for p in version_str.strip().split(".")]
    while len(parts) < 3:
        parts.append(0)
    return tuple(parts)


def is_elf_file(path: Path) -> bool:
    with path.open("rb") as fh:
        return fh.read(4) == ELF_MAGIC


def scan_with_readelf(binary: Path) -> tuple[set[str], list[dict[str, str]]] | None:
    readelf = shutil.which("readelf")
    if not readelf:
        return None

    versions: set[str] = set()
    symbols: list[dict[str, str]] = []
    seen_pairs: set[tuple[str, str]] = set()

    proc_v = subprocess.run(
        [readelf, "-W", "-V", str(binary)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc_v.returncode != 0:
        return None
    for match in GLIBC_TOKEN_RE.finditer(proc_v.stdout):
        versions.add(match.group(1))

    proc_s = subprocess.run(
        [readelf, "-W", "--dyn-syms", str(binary)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc_s.returncode == 0:
        for line in proc_s.stdout.splitlines():
            match = READELF_DYNSYM_RE.search(line)
            if match:
                sym_name, ver = match.group(1), match.group(2)
                versions.add(ver)
                pair = (sym_name, ver)
                if pair not in seen_pairs:
                    seen_pairs.add(pair)
                    symbols.append({"symbol": sym_name, "version": ver})

    return versions, symbols


def scan_with_objdump(binary: Path) -> tuple[set[str], list[dict[str, str]]] | None:
    objdump = shutil.which("objdump")
    if not objdump:
        return None

    proc = subprocess.run(
        [objdump, "-T", str(binary)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return None

    versions: set[str] = set()
    symbols: list[dict[str, str]] = []
    seen_pairs: set[tuple[str, str]] = set()
    for line in proc.stdout.splitlines():
        match = OBJDUMP_SYM_RE.search(line)
        if match:
            ver, sym_name = match.group(1), match.group(2)
            versions.add(ver)
            pair = (sym_name, ver)
            if pair not in seen_pairs:
                seen_pairs.add(pair)
                symbols.append({"symbol": sym_name, "version": ver})
        else:
            for tok in GLIBC_TOKEN_RE.finditer(line):
                versions.add(tok.group(1))

    return versions, symbols


def _extract_dynstr_bytes(data: bytes) -> bytes | None:
    """Parse ELF32/ELF64 section headers to locate `.dynstr` bytes."""
    if len(data) < 64 or data[:4] != ELF_MAGIC:
        return None

    ei_class = data[4]
    ei_data = data[5]
    if ei_class not in (1, 2) or ei_data not in (1, 2):
        return None

    endian = "<" if ei_data == 1 else ">"
    if ei_class == 2:
        # ELF64 header: e_shoff @ 40 (Q), e_shentsize @ 58 (H), e_shnum @ 60 (H), e_shstrndx @ 62 (H)
        e_shoff = struct.unpack_from(f"{endian}Q", data, 40)[0]
        e_shentsize, e_shnum, e_shstrndx = struct.unpack_from(f"{endian}HHH", data, 58)
        sh_fmt = f"{endian}IIQQQQIIQQ"
    else:
        # ELF32 header: e_shoff @ 32 (I), e_shentsize @ 46 (H), e_shnum @ 48 (H), e_shstrndx @ 50 (H)
        if len(data) < 52:
            return None
        e_shoff = struct.unpack_from(f"{endian}I", data, 32)[0]
        e_shentsize, e_shnum, e_shstrndx = struct.unpack_from(f"{endian}HHH", data, 46)
        sh_fmt = f"{endian}IIIIIIIIII"

    if e_shoff == 0 or e_shnum == 0 or e_shentsize < struct.calcsize(sh_fmt):
        return None
    if e_shoff + e_shnum * e_shentsize > len(data):
        return None

    sections: list[tuple[int, int, int, int]] = []
    for idx in range(e_shnum):
        off = e_shoff + idx * e_shentsize
        fields = struct.unpack_from(sh_fmt, data, off)
        sh_name, sh_type, sh_offset, sh_size = fields[0], fields[1], fields[4], fields[5]
        sections.append((sh_name, sh_type, sh_offset, sh_size))

    shstrtab = b""
    if e_shstrndx < len(sections):
        _, _, st_off, st_size = sections[e_shstrndx]
        if st_off + st_size <= len(data):
            shstrtab = data[st_off : st_off + st_size]

    for sh_name, sh_type, sh_offset, sh_size in sections:
        if sh_type != SHT_STRTAB or sh_offset + sh_size > len(data):
            continue
        if shstrtab and sh_name < len(shstrtab):
            end = shstrtab.find(b"\x00", sh_name)
            sec_name = shstrtab[sh_name : end if end != -1 else len(shstrtab)]
            if sec_name == b".dynstr":
                return data[sh_offset : sh_offset + sh_size]
    return None


def scan_elf_pure_python(binary: Path) -> tuple[set[str], list[dict[str, str]]]:
    """Pure-Python ELF `.dynstr` scanner (fallback when binutils are unavailable)."""
    data = binary.read_bytes()
    dynstr = _extract_dynstr_bytes(data)
    versions: set[str] = set()
    symbols: list[dict[str, str]] = []

    if dynstr is not None:
        for raw_token in dynstr.split(b"\x00"):
            if not raw_token:
                continue
            text = raw_token.decode("ascii", errors="ignore")
            match = GLIBC_TOKEN_RE.fullmatch(text)
            if match:
                versions.add(match.group(1))
    else:
        # Stripped section header table: scan NUL-terminated ASCII GLIBC tokens directly.
        for match in re.finditer(rb"\x00(GLIBC_(\d+(?:\.\d+)+))\x00", data):
            versions.add(match.group(2).decode("ascii"))

    for ver in sorted(versions, key=parse_glibc_version):
        symbols.append({"symbol": f"<dynstr:GLIBC_{ver}>", "version": ver})
    return versions, symbols


def audit_binary(
    binary: Path,
    *,
    max_glibc: str = "2.28",
    advisory: bool = False,
    method: str = "auto",
) -> dict:
    if not binary.is_file():
        raise FileNotFoundError(f"binary not found: {binary}")
    if not is_elf_file(binary):
        raise ValueError(f"not a valid ELF binary: {binary}")

    used_method = method
    versions: set[str] = set()
    symbols: list[dict[str, str]] = []

    if method == "readelf":
        res = scan_with_readelf(binary)
        if res is None:
            raise RuntimeError("readelf is not available or failed")
        versions, symbols = res
    elif method == "objdump":
        res = scan_with_objdump(binary)
        if res is None:
            raise RuntimeError("objdump is not available or failed")
        versions, symbols = res
    elif method == "pure-python":
        versions, symbols = scan_elf_pure_python(binary)
    else:
        res = scan_with_readelf(binary)
        if res is not None:
            used_method = "readelf"
            versions, symbols = res
        else:
            res = scan_with_objdump(binary)
            if res is not None:
                used_method = "objdump"
                versions, symbols = res
            else:
                used_method = "pure-python"
                versions, symbols = scan_elf_pure_python(binary)

        # If binutils found zero version entries (for example, a minimal ELF with
        # `.dynstr` tokens but no `.gnu.version_r`), verify `.dynstr` directly.
        if not versions:
            py_versions, py_symbols = scan_elf_pure_python(binary)
            if py_versions:
                used_method = f"{used_method}+pure-python-dynstr"
                versions = py_versions
                symbols = py_symbols

    max_tuple = parse_glibc_version(max_glibc)
    sorted_versions = sorted(versions, key=parse_glibc_version)
    detected_max = sorted_versions[-1] if sorted_versions else None
    exceeding_versions = [v for v in sorted_versions if parse_glibc_version(v) > max_tuple]
    exceeding_symbols = sorted(
        [s for s in symbols if parse_glibc_version(s["version"]) > max_tuple],
        key=lambda item: (parse_glibc_version(item["version"]), item["symbol"]),
    )
    compliant = len(exceeding_versions) == 0

    if compliant:
        status = "pass"
    elif advisory:
        status = "advisory"
    else:
        status = "fail"

    return {
        "binary": str(binary),
        "max_allowed_glibc": max_glibc,
        "detected_max_glibc": detected_max,
        "detected_versions": sorted_versions,
        "exceeding_versions": exceeding_versions,
        "exceeding_symbols": exceeding_symbols,
        "compliant": compliant,
        "advisory": advisory,
        "method": used_method,
        "status": status,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Audit Linux ELF binaries against a maximum GLIBC symbol version ceiling"
    )
    parser.add_argument("--binary", type=Path, required=True, help="Path to Linux ELF binary")
    parser.add_argument(
        "--max-glibc",
        default="2.28",
        help="Maximum permitted GLIBC symbol version (default: 2.28)",
    )
    parser.add_argument(
        "--advisory",
        action="store_true",
        help="Report exceeding GLIBC symbols honestly without failing exit status",
    )
    parser.add_argument("--json", action="store_true", help="Emit machine-readable JSON report")
    parser.add_argument(
        "--method",
        choices=("auto", "readelf", "objdump", "pure-python"),
        default="auto",
        help="Symbol inspection backend (default: auto)",
    )
    args = parser.parse_args(argv)

    try:
        report = audit_binary(
            args.binary,
            max_glibc=args.max_glibc,
            advisory=args.advisory,
            method=args.method,
        )
    except (FileNotFoundError, ValueError, RuntimeError) as exc:
        if args.json:
            print(json.dumps({"status": "error", "error": str(exc)}, indent=2))
        else:
            print(f"ERROR: {exc}", file=sys.stderr)
        return 2

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        detected = report["detected_max_glibc"] or "none (static / no GLIBC symbols)"
        print(
            f"[{report['status'].upper()}] {report['binary']}: "
            f"detected_max_glibc={detected} ceiling={report['max_allowed_glibc']} "
            f"method={report['method']}"
        )
        if report["exceeding_versions"]:
            print(f"  exceeding versions: {', '.join(report['exceeding_versions'])}")
            for entry in report["exceeding_symbols"][:20]:
                print(f"    - {entry['symbol']} (GLIBC_{entry['version']})")
            if len(report["exceeding_symbols"]) > 20:
                rem = len(report["exceeding_symbols"]) - 20
                print(f"    ... and {rem} more symbols")

    return 0 if (report["compliant"] or report["advisory"]) else 1


if __name__ == "__main__":
    raise SystemExit(main())
