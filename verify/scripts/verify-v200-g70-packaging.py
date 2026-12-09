#!/usr/bin/env python3
"""Offline dry-run verifier for Wave 9 G70 Global Packaging & Distribution Readiness.

Executes seven deterministic, zero-network packaging and workspace checks:
  1. npm 8-target syntax (`node --check`), launcher libc resolution, and full dry-run build.
  2. RubyGems 8-target syntax (`ruby -c` or static fallback) and `arm64-mingw-ucrt` coverage.
  3. Linux `manylinux_2_28` GLIBC symbol auditor self-test (+ optional `--binary` audit).
  4. Pure-Python Debian `.deb` archive build and member/payload inspection.
  5. RPM `.spec`, Distroless Dockerfile, and Helm chart structural lints.
  6. WinGet v1.6.0 manifest trio and Homebrew/Scoop dry-run sync bundle validation.
  7. 21-crate Cargo workspace dependency graph, publish metadata, and `1.3.0` version freeze audit.

Zero external Python dependencies (stdlib only). Never publishes or modifies external repos.
Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile
from collections import deque
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]


def _read_workspace_version() -> str:
    root_cargo = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    ver = root_cargo.get("workspace", {}).get("package", {}).get("version", "")
    if not ver:
        raise RuntimeError("Cargo.toml missing [workspace.package].version")
    return ver


FROZEN_VERSION = _read_workspace_version()

NPM_EXPECTED_TARGETS = {
    "x86_64-unknown-linux-gnu": {
        "dirName": "arks-linux-x64-gnu",
        "pkgName": "@modootoday/arks-linux-x64-gnu",
        "archive": "arks-x86_64-unknown-linux-gnu.tar.gz",
        "binName": "arks",
        "os": ["linux"],
        "cpu": ["x64"],
        "libc": ["glibc"],
    },
    "x86_64-unknown-linux-musl": {
        "dirName": "arks-linux-x64-musl",
        "pkgName": "@modootoday/arks-linux-x64-musl",
        "archive": "arks-x86_64-unknown-linux-musl.tar.gz",
        "binName": "arks",
        "os": ["linux"],
        "cpu": ["x64"],
        "libc": ["musl"],
    },
    "aarch64-unknown-linux-gnu": {
        "dirName": "arks-linux-arm64-gnu",
        "pkgName": "@modootoday/arks-linux-arm64-gnu",
        "archive": "arks-aarch64-unknown-linux-gnu.tar.gz",
        "binName": "arks",
        "os": ["linux"],
        "cpu": ["arm64"],
        "libc": ["glibc"],
    },
    "aarch64-unknown-linux-musl": {
        "dirName": "arks-linux-arm64-musl",
        "pkgName": "@modootoday/arks-linux-arm64-musl",
        "archive": "arks-aarch64-unknown-linux-musl.tar.gz",
        "binName": "arks",
        "os": ["linux"],
        "cpu": ["arm64"],
        "libc": ["musl"],
    },
    "x86_64-apple-darwin": {
        "dirName": "arks-darwin-x64",
        "pkgName": "@modootoday/arks-darwin-x64",
        "archive": "arks-x86_64-apple-darwin.tar.gz",
        "binName": "arks",
        "os": ["darwin"],
        "cpu": ["x64"],
    },
    "aarch64-apple-darwin": {
        "dirName": "arks-darwin-arm64",
        "pkgName": "@modootoday/arks-darwin-arm64",
        "archive": "arks-aarch64-apple-darwin.tar.gz",
        "binName": "arks",
        "os": ["darwin"],
        "cpu": ["arm64"],
    },
    "x86_64-pc-windows-msvc": {
        "dirName": "arks-win32-x64",
        "pkgName": "@modootoday/arks-win32-x64",
        "archive": "arks-x86_64-pc-windows-msvc.zip",
        "binName": "arks.exe",
        "os": ["win32"],
        "cpu": ["x64"],
    },
    "aarch64-pc-windows-msvc": {
        "dirName": "arks-win32-arm64",
        "pkgName": "@modootoday/arks-win32-arm64",
        "archive": "arks-aarch64-pc-windows-msvc.zip",
        "binName": "arks.exe",
        "os": ["win32"],
        "cpu": ["arm64"],
    },
}

RUBYGEMS_EXPECTED_PLATFORMS = {
    "x86_64-unknown-linux-gnu": "x86_64-linux",
    "aarch64-unknown-linux-gnu": "aarch64-linux",
    "x86_64-unknown-linux-musl": "x86_64-linux-musl",
    "aarch64-unknown-linux-musl": "aarch64-linux-musl",
    "aarch64-apple-darwin": "arm64-darwin",
    "x86_64-apple-darwin": "x86_64-darwin",
    "x86_64-pc-windows-msvc": "x64-mingw-ucrt",
    "aarch64-pc-windows-msvc": "arm64-mingw-ucrt",
}


def run_cmd(cmd: list[str], cwd: Path = REPO_ROOT) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, cwd=str(cwd), capture_output=True, text=True, check=False)


def build_synthetic_elf64(glibc_versions: list[str]) -> bytes:
    """Build a minimal valid little-endian ELF64 image with `.shstrtab` and `.dynstr`."""
    shstrtab = b"\x00.shstrtab\x00.dynstr\x00"
    dynstr_parts = [b""] + [f"GLIBC_{v}".encode("ascii") for v in glibc_versions] + [b""]
    dynstr = b"\x00".join(dynstr_parts)

    ehdr_size = 64
    shstr_off = ehdr_size
    dynstr_off = shstr_off + len(shstrtab)
    pad_len = (8 - (dynstr_off + len(dynstr)) % 8) % 8
    shoff = dynstr_off + len(dynstr) + pad_len

    # ELF64 header: e_ident(16) + e_type(H) + e_machine(H) + e_version(I) + e_entry(Q)
    # + e_phoff(Q) + e_shoff(Q) + e_flags(I) + e_ehsize(H) + e_phentsize(H) + e_phnum(H)
    # + e_shentsize(H) + e_shnum(H) + e_shstrndx(H)
    e_ident = b"\x7fELF\x02\x01\x01" + b"\x00" * 9
    ehdr = struct.pack(
        "<16sHHIQQQIHHHHHH",
        e_ident,
        2,          # ET_EXEC
        62,         # EM_X86_64
        1,          # EV_CURRENT
        0,          # e_entry
        0,          # e_phoff
        shoff,      # e_shoff
        0,          # e_flags
        64,         # e_ehsize
        0,          # e_phentsize
        0,          # e_phnum
        64,         # e_shentsize
        3,          # e_shnum (NULL, .shstrtab, .dynstr)
        1,          # e_shstrndx (.shstrtab)
    )

    sh_null = struct.pack("<IIQQQQIIQQ", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)
    sh_shstr = struct.pack("<IIQQQQIIQQ", 1, 3, 0, 0, shstr_off, len(shstrtab), 0, 0, 1, 0)
    sh_dynstr = struct.pack("<IIQQQQIIQQ", 11, 3, 0, 0, dynstr_off, len(dynstr), 0, 0, 1, 0)

    return ehdr + shstrtab + dynstr + (b"\x00" * pad_len) + sh_null + sh_shstr + sh_dynstr


def parse_ar_members(deb_bytes: bytes) -> list[tuple[str, bytes]]:
    if not deb_bytes.startswith(b"!<arch>\n"):
        raise AssertionError("missing Debian ar magic header !<arch>\\n")
    pos = 8
    members: list[tuple[str, bytes]] = []
    while pos < len(deb_bytes):
        if pos + 60 > len(deb_bytes):
            raise AssertionError(f"truncated ar header at offset {pos}")
        hdr = deb_bytes[pos : pos + 60]
        if hdr[58:60] != b"`\n":
            raise AssertionError(f"invalid ar header trailer at offset {pos}: {hdr[58:60]!r}")
        name = hdr[0:16].decode("ascii").strip().rstrip("/")
        size = int(hdr[48:58].decode("ascii").strip())
        pos += 60
        payload = deb_bytes[pos : pos + size]
        if len(payload) != size:
            raise AssertionError(f"truncated ar member {name}")
        members.append((name, payload))
        pos += size
        if size % 2 == 1:
            pos += 1
    return members


def check_1_npm() -> dict:
    errors: list[str] = []
    build_script = REPO_ROOT / "packaging" / "npm" / "build_packages.mjs"
    bin_script = REPO_ROOT / "packaging" / "npm" / "bin" / "arks.js"
    for p in (build_script, bin_script):
        if not p.is_file():
            return {"name": "npm_8_target_packaging", "passed": False, "errors": [f"missing {p.name}"]}

    node = shutil.which("node")
    if not node:
        # Zero-Node clean-room container: perform strict static audit of all 8 targets & launcher logic.
        build_src = build_script.read_text(encoding="utf-8")
        bin_src = bin_script.read_text(encoding="utf-8")
        for target, spec in NPM_EXPECTED_TARGETS.items():
            for tok in (target, spec["dirName"], spec["pkgName"], spec["archive"], spec["binName"]):
                if tok not in build_src:
                    errors.append(f"build_packages.mjs missing {target} token {tok!r}")
            if spec["pkgName"] not in bin_src:
                errors.append(f"bin/arks.js missing platform package {spec['pkgName']!r}")
            for libc_val in spec.get("libc", []):
                if f'"{libc_val}"' not in build_src and f"'{libc_val}'" not in build_src:
                    errors.append(f"build_packages.mjs missing libc metadata {libc_val!r} for {target}")
        for required_tok in ("--emit-all-optional", "optionalDependencies", "libc"):
            if required_tok not in build_src:
                errors.append(f"build_packages.mjs missing required token {required_tok!r}")
        for launcher_tok in ("glibcVersionRuntime", "ld-musl-", "resolveCandidates"):
            if launcher_tok not in bin_src:
                errors.append(f"bin/arks.js missing required libc fallback token {launcher_tok!r}")
        return {
            "name": "npm_8_target_packaging",
            "passed": len(errors) == 0,
            "targets_verified": len(NPM_EXPECTED_TARGETS),
            "node_runtime_available": False,
            "verification_mode": "static_zero_node",
            "errors": errors,
        }

    for script in (build_script, bin_script):
        res = run_cmd([node, "--check", str(script)])
        if res.returncode != 0:
            errors.append(f"node --check failed for {script.name}: {res.stderr.strip()}")

    # Verify launcher resolution across all 8 targets (including Linux glibc -> musl fallback).
    probe_js = (
        f"const mod = require({json.dumps(str(bin_script))});\n"
        "const cases = [\n"
        "  ['linux', 'x64', 'glibc', ['@modootoday/arks-linux-x64-gnu', '@modootoday/arks-linux-x64-musl']],\n"
        "  ['linux', 'x64', 'musl', ['@modootoday/arks-linux-x64-musl']],\n"
        "  ['linux', 'arm64', 'glibc', ['@modootoday/arks-linux-arm64-gnu', '@modootoday/arks-linux-arm64-musl']],\n"
        "  ['linux', 'arm64', 'musl', ['@modootoday/arks-linux-arm64-musl']],\n"
        "  ['darwin', 'x64', null, ['@modootoday/arks-darwin-x64']],\n"
        "  ['darwin', 'arm64', null, ['@modootoday/arks-darwin-arm64']],\n"
        "  ['win32', 'x64', null, ['@modootoday/arks-win32-x64']],\n"
        "  ['win32', 'arm64', null, ['@modootoday/arks-win32-arm64']],\n"
        "];\n"
        "for (const [p, a, libc, expected] of cases) {\n"
        "  const got = mod.resolveCandidates(p, a, libc).map((c) => c.pkg);\n"
        "  if (JSON.stringify(got) !== JSON.stringify(expected)) {\n"
        "    throw new Error(`mismatch for ${p}:${a}:${libc}: got=${JSON.stringify(got)} expected=${JSON.stringify(expected)}`);\n"
        "  }\n"
        "}\n"
        "console.log('OK');\n"
    )
    res = run_cmd([node, "-e", probe_js])
    if res.returncode != 0 or "OK" not in res.stdout:
        errors.append(f"arks.js resolver probe failed: {res.stderr.strip() or res.stdout.strip()}")

    with tempfile.TemporaryDirectory(prefix="arks-g70-npm-") as td:
        tmp = Path(td)
        artifacts = tmp / "artifacts"
        out_all = tmp / "out-all"
        out_single = tmp / "out-single"
        out_emit_all = tmp / "out-emit-all"
        artifacts.mkdir()

        dummy_payload = b"#!/bin/sh\necho arks\n"
        for target, spec in NPM_EXPECTED_TARGETS.items():
            archive_path = artifacts / spec["archive"]
            if spec["archive"].endswith(".zip"):
                with zipfile.ZipFile(archive_path, "w") as zf:
                    zf.writestr(f"arks-{target}/{spec['binName']}", dummy_payload)
            else:
                with tarfile.open(archive_path, "w:gz") as tf:
                    ti = tarfile.TarInfo(name=f"arks-{target}/{spec['binName']}")
                    ti.size = len(dummy_payload)
                    ti.mode = 0o755
                    tf.addfile(ti, io.BytesIO(dummy_payload))

        res = run_cmd(
            [
                node,
                str(build_script),
                "--version",
                FROZEN_VERSION,
                "--artifacts-dir",
                str(artifacts),
                "--out-dir",
                str(out_all),
            ]
        )
        if res.returncode != 0:
            errors.append(f"build_packages.mjs 8-target dry-run failed: {res.stderr.strip()}")
        else:
            for target, spec in NPM_EXPECTED_TARGETS.items():
                pkg_json_path = out_all / spec["dirName"] / "package.json"
                if not pkg_json_path.is_file():
                    errors.append(f"missing npm platform manifest: {spec['dirName']}/package.json")
                    continue
                pkg = json.loads(pkg_json_path.read_text(encoding="utf-8"))
                if pkg.get("name") != spec["pkgName"]:
                    errors.append(f"{target}: expected name {spec['pkgName']}, got {pkg.get('name')}")
                if pkg.get("version") != FROZEN_VERSION:
                    errors.append(f"{target}: expected version {FROZEN_VERSION}, got {pkg.get('version')}")
                if pkg.get("os") != spec["os"] or pkg.get("cpu") != spec["cpu"]:
                    errors.append(f"{target}: os/cpu mismatch: {pkg.get('os')}/{pkg.get('cpu')}")
                expected_libc = spec.get("libc")
                if expected_libc is not None:
                    if pkg.get("libc") != expected_libc:
                        errors.append(f"{target}: expected libc {expected_libc}, got {pkg.get('libc')}")
                elif "libc" in pkg:
                    errors.append(f"{target}: unexpected libc field on non-Linux target")

            root_pkg_path = out_all / "arks" / "package.json"
            if not root_pkg_path.is_file():
                errors.append("missing root @modootoday/arks package.json")
            else:
                root_pkg = json.loads(root_pkg_path.read_text(encoding="utf-8"))
                opt_deps = root_pkg.get("optionalDependencies", {})
                expected_opt = {spec["pkgName"]: FROZEN_VERSION for spec in NPM_EXPECTED_TARGETS.values()}
                if opt_deps != expected_opt:
                    errors.append(
                        f"root optionalDependencies mismatch: got {sorted(opt_deps.keys())} "
                        f"expected {sorted(expected_opt.keys())}"
                    )

        # Verify single-target vs --emit-all-optional behavior.
        dummy_bin = tmp / "arks-bin"
        dummy_bin.write_bytes(dummy_payload)
        res_single = run_cmd(
            [
                node,
                str(build_script),
                "--version",
                FROZEN_VERSION,
                "--single-binary",
                f"x86_64-unknown-linux-gnu={dummy_bin}",
                "--out-dir",
                str(out_single),
            ]
        )
        if res_single.returncode != 0:
            errors.append(f"single-binary npm dry-run failed: {res_single.stderr.strip()}")
        else:
            single_opt = json.loads((out_single / "arks" / "package.json").read_text(encoding="utf-8")).get(
                "optionalDependencies", {}
            )
            if list(single_opt.keys()) != ["@modootoday/arks-linux-x64-gnu"]:
                errors.append(f"single-binary optionalDependencies unexpected: {single_opt}")

        res_emit = run_cmd(
            [
                node,
                str(build_script),
                "--version",
                FROZEN_VERSION,
                "--single-binary",
                f"x86_64-unknown-linux-gnu={dummy_bin}",
                "--emit-all-optional",
                "--out-dir",
                str(out_emit_all),
            ]
        )
        if res_emit.returncode != 0:
            errors.append(f"--emit-all-optional npm dry-run failed: {res_emit.stderr.strip()}")
        else:
            emit_opt = json.loads((out_emit_all / "arks" / "package.json").read_text(encoding="utf-8")).get(
                "optionalDependencies", {}
            )
            if len(emit_opt) != 8:
                errors.append(f"--emit-all-optional expected 8 optionalDependencies, got {len(emit_opt)}")

    return {
        "name": "npm_8_target_packaging",
        "passed": len(errors) == 0,
        "targets_verified": len(NPM_EXPECTED_TARGETS),
        "node_runtime_available": True,
        "verification_mode": "node_exec",
        "errors": errors,
    }


def check_2_rubygems() -> dict:
    errors: list[str] = []
    rb_script = REPO_ROOT / "packaging" / "rubygems" / "build_gems.rb"
    src = rb_script.read_text(encoding="utf-8")

    ruby = shutil.which("ruby")
    syntax_mode = "static"
    if ruby:
        syntax_mode = "ruby -c"
        res = run_cmd([ruby, "-c", str(rb_script)])
        if res.returncode != 0:
            errors.append(f"ruby -c failed: {res.stderr.strip()}")

    for target, platform in RUBYGEMS_EXPECTED_PLATFORMS.items():
        if f'"{target}"' not in src:
            errors.append(f"missing RubyGems target triple: {target}")
        if f'platform: "{platform}"' not in src:
            errors.append(f"missing RubyGems platform {platform} for {target}")

    arm64_gem_built = False
    if ruby and not errors:
        with tempfile.TemporaryDirectory(prefix="arks-g70-gem-") as td:
            tmp = Path(td)
            dummy_exe = tmp / "arks.exe"
            dummy_exe.write_bytes(b"MZ-synthetic-arm64")
            out_dir = tmp / "gems"
            res = run_cmd(
                [
                    ruby,
                    str(rb_script),
                    "--version",
                    FROZEN_VERSION,
                    "--single-binary",
                    f"aarch64-pc-windows-msvc={dummy_exe}",
                    "--out-dir",
                    str(out_dir),
                ]
            )
            expected_gem = out_dir / f"arks-{FROZEN_VERSION}-arm64-mingw-ucrt.gem"
            if res.returncode != 0 or not expected_gem.is_file():
                errors.append(f"failed to build arm64-mingw-ucrt gem: {res.stderr.strip() or res.stdout.strip()}")
            else:
                arm64_gem_built = True

    return {
        "name": "rubygems_8_target_packaging",
        "passed": len(errors) == 0,
        "syntax_mode": syntax_mode,
        "targets_verified": len(RUBYGEMS_EXPECTED_PLATFORMS),
        "arm64_mingw_ucrt_dry_run_built": arm64_gem_built,
        "errors": errors,
    }


def check_3_manylinux_audit(binary_path: Path | None, strict_glibc: bool) -> dict:
    errors: list[str] = []
    auditor = REPO_ROOT / "packaging" / "linux" / "audit_manylinux_2_28.py"
    binary_audit_report: dict | None = None

    with tempfile.TemporaryDirectory(prefix="arks-g70-elf-") as td:
        tmp = Path(td)
        pass_elf = tmp / "pass.elf"
        fail_elf = tmp / "fail.elf"
        static_elf = tmp / "static.elf"

        pass_elf.write_bytes(build_synthetic_elf64(["2.2.5", "2.17", "2.28"]))
        fail_elf.write_bytes(build_synthetic_elf64(["2.17", "2.28", "2.39"]))
        static_elf.write_bytes(build_synthetic_elf64([]))

        res_pass = run_cmd(
            [sys.executable, str(auditor), "--binary", str(pass_elf), "--max-glibc", "2.28", "--json"]
        )
        if res_pass.returncode != 0:
            errors.append(f"synthetic pass ELF unexpectedly failed (rc={res_pass.returncode}): {res_pass.stderr}")
        else:
            rep = json.loads(res_pass.stdout)
            if not rep.get("compliant") or rep.get("detected_max_glibc") != "2.28":
                errors.append(f"synthetic pass ELF report mismatch: {rep}")

        res_fail = run_cmd(
            [sys.executable, str(auditor), "--binary", str(fail_elf), "--max-glibc", "2.28", "--json"]
        )
        if res_fail.returncode != 1:
            errors.append(f"synthetic fail ELF expected rc=1, got rc={res_fail.returncode}")
        else:
            rep = json.loads(res_fail.stdout)
            if rep.get("compliant") is not False or rep.get("detected_max_glibc") != "2.39":
                errors.append(f"synthetic fail ELF report mismatch: {rep}")
            if rep.get("exceeding_versions") != ["2.39"]:
                errors.append(f"synthetic fail ELF exceeding_versions mismatch: {rep.get('exceeding_versions')}")

        res_adv = run_cmd(
            [
                sys.executable,
                str(auditor),
                "--binary",
                str(fail_elf),
                "--max-glibc",
                "2.28",
                "--advisory",
                "--json",
            ]
        )
        if res_adv.returncode != 0:
            errors.append(f"synthetic advisory ELF expected rc=0, got rc={res_adv.returncode}")
        else:
            rep = json.loads(res_adv.stdout)
            if rep.get("compliant") is not False or rep.get("status") != "advisory":
                errors.append(f"synthetic advisory ELF report mismatch: {rep}")

        res_static = run_cmd(
            [sys.executable, str(auditor), "--binary", str(static_elf), "--max-glibc", "2.28", "--json"]
        )
        if res_static.returncode != 0:
            errors.append(f"synthetic static ELF expected rc=0, got rc={res_static.returncode}")
        else:
            rep = json.loads(res_static.stdout)
            if not rep.get("compliant") or rep.get("detected_max_glibc") is not None:
                errors.append(f"synthetic static ELF report mismatch: {rep}")

    if binary_path is not None:
        cmd = [sys.executable, str(auditor), "--binary", str(binary_path), "--max-glibc", "2.28", "--json"]
        if not strict_glibc:
            cmd.append("--advisory")
        res_bin = run_cmd(cmd)
        if res_bin.stdout.strip():
            try:
                binary_audit_report = json.loads(res_bin.stdout)
            except json.JSONDecodeError:
                errors.append(f"supplied --binary audit emitted invalid JSON: {res_bin.stdout[:200]}")
        if res_bin.returncode != 0:
            errors.append(
                f"supplied --binary audit failed (rc={res_bin.returncode}): {res_bin.stderr.strip() or res_bin.stdout.strip()}"
            )

    return {
        "name": "manylinux_2_28_glibc_audit",
        "passed": len(errors) == 0,
        "synthetic_cases_passed": len(errors) == 0,
        "binary_audit": binary_audit_report,
        "errors": errors,
    }


def check_4_deb_builder() -> dict:
    errors: list[str] = []
    deb_builder = REPO_ROOT / "packaging" / "deb" / "build_deb.py"
    dpkg_deb = shutil.which("dpkg-deb")
    dpkg_deb_verified = False

    with tempfile.TemporaryDirectory(prefix="arks-g70-deb-") as td:
        tmp = Path(td)
        dummy_bin = tmp / "arks"
        dummy_payload = build_synthetic_elf64(["2.17", "2.28"])
        dummy_bin.write_bytes(dummy_payload)

        for arch in ("amd64", "arm64"):
            deb_out = tmp / f"arks_{FROZEN_VERSION}_{arch}.deb"
            res = run_cmd(
                [
                    sys.executable,
                    str(deb_builder),
                    "--version",
                    FROZEN_VERSION,
                    "--arch",
                    arch,
                    "--binary",
                    str(dummy_bin),
                    "--out",
                    str(deb_out),
                ]
            )
            if res.returncode != 0 or not deb_out.is_file():
                errors.append(f"build_deb.py failed for {arch}: {res.stderr.strip()}")
                continue

            deb_bytes = deb_out.read_bytes()
            try:
                members = parse_ar_members(deb_bytes)
            except AssertionError as exc:
                errors.append(f"{arch} .deb ar parse error: {exc}")
                continue

            member_names = [m[0] for m in members]
            if member_names != ["debian-binary", "control.tar.gz", "data.tar.gz"]:
                errors.append(f"{arch} .deb member list mismatch: {member_names}")
                continue

            member_map = dict(members)
            if member_map["debian-binary"] != b"2.0\n":
                errors.append(f"{arch} debian-binary payload mismatch: {member_map['debian-binary']!r}")

            with tarfile.open(fileobj=io.BytesIO(member_map["control.tar.gz"]), mode="r:gz") as ctf:
                ctrl_names = {m.name.lstrip("./") for m in ctf.getmembers()}
                if "control" not in ctrl_names or "md5sums" not in ctrl_names:
                    errors.append(f"{arch} control.tar.gz missing control/md5sums: {ctrl_names}")
                else:
                    ctrl_member = next(m for m in ctf.getmembers() if m.name.lstrip("./") == "control")
                    ctrl_text = ctf.extractfile(ctrl_member).read().decode("utf-8")
                    for needle in (
                        "Package: arks",
                        f"Version: {FROZEN_VERSION}",
                        f"Architecture: {arch}",
                    ):
                        if needle not in ctrl_text:
                            errors.append(f"{arch} control missing '{needle}'")

            with tarfile.open(fileobj=io.BytesIO(member_map["data.tar.gz"]), mode="r:gz") as dtf:
                data_members = {m.name.lstrip("./"): m for m in dtf.getmembers()}
                if "usr/bin/arks" not in data_members:
                    errors.append(f"{arch} data.tar.gz missing usr/bin/arks")
                else:
                    bin_m = data_members["usr/bin/arks"]
                    if (bin_m.mode & 0o777) != 0o755:
                        errors.append(f"{arch} usr/bin/arks mode {oct(bin_m.mode)} != 0o755")
                    if dtf.extractfile(bin_m).read() != dummy_payload:
                        errors.append(f"{arch} usr/bin/arks payload bytes mismatch")
                if "usr/share/doc/arks/copyright" not in data_members:
                    errors.append(f"{arch} data.tar.gz missing usr/share/doc/arks/copyright")
                else:
                    copy_text = dtf.extractfile(data_members["usr/share/doc/arks/copyright"]).read().decode("utf-8")
                    if "Apache-2.0" not in copy_text or "MIT" not in copy_text:
                        errors.append(f"{arch} copyright file missing dual license text")

            if dpkg_deb and arch == "amd64":
                info_res = run_cmd([dpkg_deb, "--info", str(deb_out)])
                if info_res.returncode != 0:
                    errors.append(f"dpkg-deb --info rejected generated deb: {info_res.stderr.strip()}")
                else:
                    dpkg_deb_verified = True

    return {
        "name": "debian_deb_pure_python_builder",
        "passed": len(errors) == 0,
        "arches_verified": ["amd64", "arm64"],
        "dpkg_deb_cross_check": dpkg_deb_verified,
        "errors": errors,
    }


def check_5_rpm_distroless_helm() -> dict:
    errors: list[str] = []

    # 5a. RPM spec lint
    rpm_spec = REPO_ROOT / "packaging" / "rpm" / "arks.spec"
    if not rpm_spec.is_file():
        errors.append("missing packaging/rpm/arks.spec")
    else:
        spec_text = rpm_spec.read_text(encoding="utf-8")
        rpm_patterns = [
            (r"^Name:\s+arks$", "Name: arks"),
            (r"^Version:\s+%\{arks_version\}$", "Version: %{arks_version}"),
            (r"^License:\s+Apache-2\.0 OR MIT$", "License: Apache-2.0 OR MIT"),
            (r"^%files$", "%files section"),
            (r"%\{_bindir\}/arks", "%{_bindir}/arks"),
            (r"^%doc\s+README\.md", "%doc README.md"),
            (r"^%license\s+LICENSE", "%license"),
        ]
        for pattern, label in rpm_patterns:
            if not re.search(pattern, spec_text, re.MULTILINE):
                errors.append(f"packaging/rpm/arks.spec missing required directive: {label}")

    # 5b. Distroless Dockerfile lint
    dockerfile = REPO_ROOT / "deploy" / "Dockerfile.distroless"
    if not dockerfile.is_file():
        errors.append("missing deploy/Dockerfile.distroless")
    else:
        df_text = dockerfile.read_text(encoding="utf-8")
        df_required = [
            "FROM rust:1.89-bookworm AS builder",
            "FROM gcr.io/distroless/cc-debian12:nonroot",
            "USER 65532:65532",
            "EXPOSE 8080 2222",
            'ENTRYPOINT ["/usr/local/bin/arks", "serve"]',
        ]
        for needle in df_required:
            if needle not in df_text:
                errors.append(f"deploy/Dockerfile.distroless missing '{needle}'")

    # 5c. Helm chart lint
    helm_root = REPO_ROOT / "deploy" / "helm" / "arks"
    chart_yaml = helm_root / "Chart.yaml"
    values_yaml = helm_root / "values.yaml"
    templates_dir = helm_root / "templates"
    template_files = sorted(templates_dir.glob("*.yaml")) if templates_dir.is_dir() else []

    if not chart_yaml.is_file():
        errors.append("missing deploy/helm/arks/Chart.yaml")
    else:
        chart_text = chart_yaml.read_text(encoding="utf-8")
        for needle in ("apiVersion: v2", "name: arks", "type: application", "version:", "appVersion:"):
            if needle not in chart_text:
                errors.append(f"Chart.yaml missing '{needle}'")

    if not values_yaml.is_file():
        errors.append("missing deploy/helm/arks/values.yaml")
    else:
        values_text = values_yaml.read_text(encoding="utf-8")
        for needle in ("replicaCount:", "repository:", "httpPort: 8080", "sshPort: 2222", "resources:"):
            if needle not in values_text:
                errors.append(f"values.yaml missing '{needle}'")

    if not template_files:
        errors.append("missing Helm template YAML files under deploy/helm/arks/templates/")
    else:
        found_kinds: set[str] = set()
        for tmpl in template_files:
            text = tmpl.read_text(encoding="utf-8")
            if text.count("{{") != text.count("}}"):
                errors.append(f"unbalanced Helm template delimiters in {tmpl.name}")
            m = re.search(r"^kind:\s+(\S+)", text, re.MULTILINE)
            if m:
                found_kinds.add(m.group(1))
        for required_kind in ("Deployment", "Service"):
            if required_kind not in found_kinds:
                errors.append(f"Helm templates missing kind: {required_kind}")

    return {
        "name": "rpm_distroless_helm_lints",
        "passed": len(errors) == 0,
        "helm_templates_checked": [p.name for p in template_files],
        "errors": errors,
    }


def check_6_winget_and_sync() -> dict:
    errors: list[str] = []
    winget_script = REPO_ROOT / "packaging" / "winget" / "render_winget.py"
    sync_script = REPO_ROOT / "packaging" / "sync" / "render_tap_and_scoop_sync.py"

    sha_x64 = "a" * 64
    sha_arm64 = "b" * 64

    with tempfile.TemporaryDirectory(prefix="arks-g70-winget-sync-") as td:
        tmp = Path(td)
        winget_dir = tmp / "winget"
        res_wg = run_cmd(
            [
                sys.executable,
                str(winget_script),
                "--version",
                FROZEN_VERSION,
                "--sha256-x64",
                sha_x64,
                "--sha256-arm64",
                sha_arm64,
                "--out-dir",
                str(winget_dir),
            ]
        )
        if res_wg.returncode != 0:
            errors.append(f"render_winget.py failed: {res_wg.stderr.strip()}")
        else:
            v_file = winget_dir / "modootoday.arks.yaml"
            i_file = winget_dir / "modootoday.arks.installer.yaml"
            l_file = winget_dir / "modootoday.arks.locale.en-US.yaml"
            for f in (v_file, i_file, l_file):
                if not f.is_file():
                    errors.append(f"missing WinGet manifest: {f.name}")
            if v_file.is_file():
                vt = v_file.read_text(encoding="utf-8")
                for needle in (
                    "PackageIdentifier: modootoday.arks",
                    f"PackageVersion: {FROZEN_VERSION}",
                    "ManifestType: version",
                    "ManifestVersion: 1.6.0",
                ):
                    if needle not in vt:
                        errors.append(f"{v_file.name} missing '{needle}'")
            if i_file.is_file():
                it = i_file.read_text(encoding="utf-8")
                for needle in (
                    "InstallerType: zip",
                    "Architecture: x64",
                    "Architecture: arm64",
                    "NestedInstallerType: portable",
                    f"InstallerSha256: {sha_x64.upper()}",
                    f"InstallerSha256: {sha_arm64.upper()}",
                    "ManifestType: installer",
                    "ManifestVersion: 1.6.0",
                ):
                    if needle not in it:
                        errors.append(f"{i_file.name} missing '{needle}'")
            if l_file.is_file():
                lt = l_file.read_text(encoding="utf-8")
                for needle in (
                    "Publisher: modootoday",
                    "License: Apache-2.0 OR MIT",
                    "ManifestType: defaultLocale",
                    "ManifestVersion: 1.6.0",
                ):
                    if needle not in lt:
                        errors.append(f"{l_file.name} missing '{needle}'")

        # Homebrew + Scoop dry-run sync bundle
        checksums_file = tmp / "SHA256SUMS"
        checksum_lines = [
            f"{'1' * 64}  arks-aarch64-apple-darwin.tar.gz",
            f"{'2' * 64}  arks-x86_64-apple-darwin.tar.gz",
            f"{'3' * 64}  arks-x86_64-unknown-linux-gnu.tar.gz",
            f"{'4' * 64}  arks-aarch64-unknown-linux-gnu.tar.gz",
            f"{sha_x64}  arks-x86_64-pc-windows-msvc.zip",
            f"{sha_arm64}  arks-aarch64-pc-windows-msvc.zip",
        ]
        checksums_file.write_text("\n".join(checksum_lines) + "\n", encoding="utf-8")

        sync_dir = tmp / "sync"
        res_sync = run_cmd(
            [
                sys.executable,
                str(sync_script),
                "--tag",
                f"v{FROZEN_VERSION}",
                "--checksums",
                str(checksums_file),
                "--out-dir",
                str(sync_dir),
            ]
        )
        if res_sync.returncode != 0:
            errors.append(f"render_tap_and_scoop_sync.py failed: {res_sync.stderr.strip()}")
        else:
            formula_path = sync_dir / "Formula" / "arks.rb"
            scoop_path = sync_dir / "bucket" / "arks.json"
            plan_path = sync_dir / "sync-plan.json"
            for p in (formula_path, scoop_path, plan_path):
                if not p.is_file():
                    errors.append(f"missing sync dry-run artifact: {p.relative_to(sync_dir)}")
                elif b"\r\n" in p.read_bytes():
                    errors.append(
                        f"sync dry-run artifact contains CRLF instead of LF: {p.relative_to(sync_dir)}"
                    )

            if formula_path.is_file():
                ft = formula_path.read_text(encoding="utf-8")
                if f'version "{FROZEN_VERSION}"' not in ft or "class Arks < Formula" not in ft:
                    errors.append("Formula/arks.rb missing expected class or version header")
                ruby = shutil.which("ruby")
                if ruby:
                    rb_chk = run_cmd([ruby, "-c", str(formula_path)])
                    if rb_chk.returncode != 0:
                        errors.append(f"Formula/arks.rb failed ruby -c: {rb_chk.stderr.strip()}")

            if scoop_path.is_file():
                sc = json.loads(scoop_path.read_text(encoding="utf-8"))
                if sc.get("version") != FROZEN_VERSION or set(sc.get("architecture", {}).keys()) != {"64bit", "arm64"}:
                    errors.append(f"bucket/arks.json version/arch mismatch: {sc.get('version')} {sc.get('architecture', {}).keys()}")

            if plan_path.is_file():
                plan = json.loads(plan_path.read_text(encoding="utf-8"))
                if plan.get("mode") != "dry_run" or plan.get("push_executed") is not False:
                    errors.append(f"sync-plan.json must be strict dry_run: {plan}")
                if plan.get("external_repos_modified") is not False:
                    errors.append("sync-plan.json external_repos_modified must be false")
                if formula_path.is_file():
                    expected_f_sha = hashlib.sha256(formula_path.read_bytes()).hexdigest()
                    if plan["targets"]["homebrew_tap"]["rendered_sha256"] != expected_f_sha:
                        errors.append("sync-plan.json homebrew_tap digest mismatch")
                if scoop_path.is_file():
                    expected_s_sha = hashlib.sha256(scoop_path.read_bytes()).hexdigest()
                    if plan["targets"]["scoop_bucket"]["rendered_sha256"] != expected_s_sha:
                        errors.append("sync-plan.json scoop_bucket digest mismatch")

    return {
        "name": "winget_and_tap_scoop_sync",
        "passed": len(errors) == 0,
        "errors": errors,
    }


def _collect_normal_deps(crate_toml: dict, workspace_names: set[str]) -> set[str]:
    deps: set[str] = set()
    for section in ("dependencies", "build-dependencies"):
        for dep_name in crate_toml.get(section, {}):
            if dep_name in workspace_names:
                deps.add(dep_name)
    for target_cfg in crate_toml.get("target", {}).values():
        if isinstance(target_cfg, dict):
            for section in ("dependencies", "build-dependencies"):
                for dep_name in target_cfg.get(section, {}):
                    if dep_name in workspace_names:
                        deps.add(dep_name)
    return deps


def check_7_cargo_workspace_audit() -> dict:
    errors: list[str] = []
    root_cargo = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    pypi_toml = tomllib.loads((REPO_ROOT / "packaging" / "pypi" / "pyproject.toml").read_text(encoding="utf-8"))

    ws = root_cargo.get("workspace", {})
    ws_pkg = ws.get("package", {})
    ws_version = ws_pkg.get("version")
    pypi_version = pypi_toml.get("project", {}).get("version")

    if ws_version != FROZEN_VERSION:
        errors.append(f"root Cargo.toml version is '{ws_version}', must remain frozen at '{FROZEN_VERSION}'")
    if pypi_version != FROZEN_VERSION:
        errors.append(
            f"packaging/pypi/pyproject.toml version is '{pypi_version}', must remain frozen at '{FROZEN_VERSION}'"
        )

    members = ws.get("members", [])
    if len(members) != 21:
        errors.append(f"expected 21 Cargo workspace members, found {len(members)}")

    crates: dict[str, dict] = {}
    bins_declared: list[str] = []

    for member_rel in members:
        manifest_path = REPO_ROOT / member_rel / "Cargo.toml"
        if not manifest_path.is_file():
            errors.append(f"missing member manifest: {member_rel}/Cargo.toml")
            continue
        parsed = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        pkg = parsed.get("package", {})
        name = pkg.get("name")
        if not name:
            errors.append(f"{member_rel}/Cargo.toml missing package.name")
            continue
        crates[name] = parsed

        if pkg.get("publish") is False:
            errors.append(f"{name}: publish = false (all 21 workspace crates must be publishable)")
        if pkg.get("version") != {"workspace": True}:
            errors.append(f"{name}: expected version.workspace = true, got {pkg.get('version')!r}")
        if not pkg.get("license"):
            errors.append(f"{name}: missing license")
        if not pkg.get("description") or not isinstance(pkg.get("description"), str):
            errors.append(f"{name}: missing description")
        if not pkg.get("repository"):
            errors.append(f"{name}: missing repository")
        if parsed.get("bin"):
            bins_declared.append(name)

    if bins_declared != ["arks"]:
        errors.append(f"single-binary invariant violated: [[bin]] declared in {bins_declared}")

    ws_deps = ws.get("dependencies", {})
    for crate_name in crates:
        entry = ws_deps.get(crate_name)
        if not isinstance(entry, dict) or entry.get("version") != FROZEN_VERSION:
            errors.append(
                f"workspace.dependencies.{crate_name} version must remain '{FROZEN_VERSION}', got {entry!r}"
            )

    # Topological sort via Kahn's algorithm on normal/build/target intra-workspace edges.
    workspace_names = set(crates.keys())
    deps_map: dict[str, set[str]] = {}
    dependents: dict[str, set[str]] = {c: set() for c in workspace_names}
    in_degree: dict[str, int] = {c: 0 for c in workspace_names}

    for cname, ctoml in crates.items():
        cdeps = _collect_normal_deps(ctoml, workspace_names)
        cdeps.discard(cname)
        deps_map[cname] = cdeps
        in_degree[cname] = len(cdeps)
        for dep in cdeps:
            dependents[dep].add(cname)

    queue: deque[str] = deque(sorted(c for c, deg in in_degree.items() if deg == 0))
    topo_order: list[str] = []
    while queue:
        node = queue.popleft()
        topo_order.append(node)
        for nxt in sorted(dependents[node]):
            in_degree[nxt] -= 1
            if in_degree[nxt] == 0:
                queue.append(nxt)

    if len(topo_order) != len(workspace_names):
        cyclic = sorted(workspace_names - set(topo_order))
        errors.append(f"cyclic intra-workspace Cargo dependency detected involving: {cyclic}")

    # Cross-check scripts/bootstrap-crates-publish.sh publish order when present.
    bootstrap_script = REPO_ROOT / "scripts" / "bootstrap-crates-publish.sh"
    bootstrap_order_valid = False
    if bootstrap_script.is_file():
        btext = bootstrap_script.read_text(encoding="utf-8")
        m = re.search(r"CRATES=\((.*?)\)", btext, re.DOTALL)
        if not m:
            errors.append("scripts/bootstrap-crates-publish.sh missing CRATES=(...) array")
        else:
            listed = [tok.strip() for tok in m.group(1).split() if tok.strip() and not tok.strip().startswith("#")]
            if set(listed) != workspace_names or len(listed) != 21:
                errors.append(
                    f"bootstrap-crates-publish.sh crate set mismatch: missing={sorted(workspace_names - set(listed))} "
                    f"extra={sorted(set(listed) - workspace_names)}"
                )
            else:
                pos = {c: idx for idx, c in enumerate(listed)}
                order_errs = []
                for cname, cdeps in deps_map.items():
                    for dep in cdeps:
                        if pos[dep] >= pos[cname]:
                            order_errs.append(f"{dep} must precede {cname}")
                if order_errs:
                    errors.append(f"bootstrap-crates-publish.sh topological violation: {order_errs}")
                else:
                    bootstrap_order_valid = True

    return {
        "name": "cargo_21_crate_workspace_audit",
        "passed": len(errors) == 0,
        "member_count": len(members),
        "workspace_version": ws_version,
        "pypi_version": pypi_version,
        "topological_publish_order": topo_order,
        "bootstrap_script_order_valid": bootstrap_order_valid,
        "errors": errors,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify G70 global packaging and distribution readiness offline")
    parser.add_argument(
        "--binary",
        type=Path,
        default=None,
        help="Optional Linux ELF binary to audit with packaging/linux/audit_manylinux_2_28.py",
    )
    parser.add_argument(
        "--strict-glibc",
        action="store_true",
        help="Fail check 3 if --binary exceeds GLIBC 2.28 (default: advisory for host-built binaries)",
    )
    parser.add_argument("--json-out", type=Path, default=None, help="Optional file path to write JSON report")
    parser.add_argument("--json", action="store_true", help="Print full JSON report to stdout")
    args = parser.parse_args(argv)

    checks = [
        check_1_npm(),
        check_2_rubygems(),
        check_3_manylinux_audit(args.binary, args.strict_glibc),
        check_4_deb_builder(),
        check_5_rpm_distroless_helm(),
        check_6_winget_and_sync(),
        check_7_cargo_workspace_audit(),
    ]

    all_passed = all(c["passed"] for c in checks)
    report = {
        "gate": "G70",
        "name": "Global Packaging & Distribution Readiness (offline dry-run)",
        "frozen_version": FROZEN_VERSION,
        "external_publish_executed": False,
        "passed": all_passed,
        "checks_passed": sum(1 for c in checks if c["passed"]),
        "checks_total": len(checks),
        "checks": checks,
    }

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        for item in checks:
            tag = "PASS" if item["passed"] else "FAIL"
            print(f"[{tag}] {item['name']}")
            for err in item.get("errors", []):
                print(f"  - {err}")
        print(
            f"G70 summary: {report['checks_passed']}/{report['checks_total']} checks passed "
            f"(version={FROZEN_VERSION}, external_publish=false)"
        )

    return 0 if all_passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
