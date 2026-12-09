#!/usr/bin/env python3
"""Clean-room IP, SPDX license, dependency graph, and subprocess gate (G40).

Enforces ADR 20261129153000 (D1) and SoT arks-v2-nextgen-kinetic-architecture §2:
1. Every workspace crate declares `Apache-2.0 OR MIT`.
2. Every resolved package in `cargo metadata --locked` satisfies a strictly
   permissive SPDX selection (zero required GPL/LGPL/AGPL/SSPL/MPL).
3. Zero `gix*` and zero `celir*` crates in `Cargo.lock` / `cargo metadata`.
4. Zero product-path `Command::new("git"|"gh"|"jj"|"sl"|"python"|"python3"|"node"|"npx"|"npx.cmd")`
   spawns outside `#[cfg(test)]` blocks and `tests/`.
5. Zero accidental attribution/copy headers from `jj-vcs/jj` or `meta/sapling`.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import subprocess
import sys
from typing import Any

PERMISSIVE_ATOMS = {
    "MIT",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-1-Clause",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "0BSD",
    "ISC",
    "Zlib",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "Unlicense",
    "CC0-1.0",
    "BSL-1.0",
    "CDLA-Permissive-2.0",
    "OpenSSL",
}

FORBIDDEN_CRATE_PREFIXES = ("gix", "celir", "jj-", "sapling", "edenfs", "mononoke")

FORBIDDEN_SPAWN_RE = re.compile(
    r'Command::new\(\s*"(git|gh|jj|sl|python|python3|node|npx|npx\.cmd)"\s*\)'
)

FORBIDDEN_PROVENANCE_RE = re.compile(
    r"(?:Copyright.*(?:Meta Platforms|Facebook|Jujutsu Authors)|SPDX-License-Identifier:\s*(?:GPL|LGPL|AGPL))",
    re.IGNORECASE,
)


def tokenize_spdx(expr: str) -> list[str]:
    normalized = expr.replace("/", " OR ")
    tokens: list[str] = []
    i = 0
    n = len(normalized)
    while i < n:
        ch = normalized[i]
        if ch.isspace():
            i += 1
        elif ch in "()":
            tokens.append(ch)
            i += 1
        else:
            j = i
            while j < n and not normalized[j].isspace() and normalized[j] not in "()":
                j += 1
            tokens.append(normalized[i:j])
            i = j
    # Merge "X WITH Y" into a single atom token.
    merged: list[str] = []
    k = 0
    while k < len(tokens):
        if k + 2 < len(tokens) and tokens[k + 1] == "WITH":
            merged.append(f"{tokens[k]} WITH {tokens[k + 2]}")
            k += 3
        else:
            merged.append(tokens[k])
            k += 1
    return merged


def eval_spdx_permissive(expr: str) -> bool:
    """Return True iff the SPDX expression has a valid selection using only PERMISSIVE_ATOMS."""
    if not expr or not expr.strip():
        return False
    tokens = tokenize_spdx(expr)
    pos = 0

    def parse_or() -> bool:
        nonlocal pos
        val = parse_and()
        while pos < len(tokens) and tokens[pos] == "OR":
            pos += 1
            rhs = parse_and()
            val = val or rhs
        return val

    def parse_and() -> bool:
        nonlocal pos
        val = parse_primary()
        while pos < len(tokens) and tokens[pos] == "AND":
            pos += 1
            rhs = parse_primary()
            val = val and rhs
        return val

    def parse_primary() -> bool:
        nonlocal pos
        if pos >= len(tokens):
            return False
        tok = tokens[pos]
        if tok == "(":
            pos += 1
            val = parse_or()
            if pos < len(tokens) and tokens[pos] == ")":
                pos += 1
            return val
        pos += 1
        return tok in PERMISSIVE_ATOMS

    result = parse_or()
    return result and pos == len(tokens)


def strip_cfg_test_tail(src: str) -> str:
    """Strip inline `#[cfg(test)] mod ...` tails while keeping non-test product code."""
    lines = src.splitlines()
    out: list[str] = []
    skipping = False
    brace_depth = 0
    pending_test = False
    for line in lines:
        stripped = line.strip()
        if not skipping:
            if stripped.startswith("#[cfg(test)]"):
                pending_test = True
                continue
            if pending_test:
                if "{" in line:
                    skipping = True
                    brace_depth = line.count("{") - line.count("}")
                    if brace_depth <= 0:
                        skipping = False
                    pending_test = False
                    continue
                if stripped.endswith(";"):
                    pending_test = False
                    continue
                if stripped.startswith("#["):
                    continue
                pending_test = False
            out.append(line)
        else:
            brace_depth += line.count("{") - line.count("}")
            if brace_depth <= 0:
                skipping = False
    return "\n".join(out)


def strip_line_comments(line: str) -> str:
    idx = line.find("//")
    return line[:idx] if idx >= 0 else line


def check_cargo_metadata(repo_root: pathlib.Path) -> tuple[list[str], dict[str, Any]]:
    errors: list[str] = []
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=repo_root,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        errors.append(f"cargo metadata failed: {proc.stderr.strip()}")
        return errors, {}

    meta = json.loads(proc.stdout)
    ws_ids = set(meta.get("workspace_members", []))
    packages = meta.get("packages", [])

    forbidden_crates: list[str] = []
    non_permissive: list[str] = []
    bad_ws_license: list[str] = []

    for pkg in packages:
        name = pkg.get("name", "")
        version = pkg.get("version", "")
        lic = pkg.get("license") or ""
        pkg_id = pkg.get("id", "")

        lname = name.lower()
        if any(lname.startswith(pfx) for pfx in FORBIDDEN_CRATE_PREFIXES):
            forbidden_crates.append(f"{name}@{version}")

        if pkg_id in ws_ids:
            if lic != "Apache-2.0 OR MIT":
                bad_ws_license.append(f"{name}@{version} (license={lic!r})")
        else:
            if not eval_spdx_permissive(lic):
                non_permissive.append(f"{name}@{version} (license={lic!r})")

    if forbidden_crates:
        errors.append(f"forbidden crate(s) in graph: {', '.join(sorted(forbidden_crates))}")
    if bad_ws_license:
        errors.append(
            f"workspace crate(s) missing 'Apache-2.0 OR MIT': {', '.join(sorted(bad_ws_license))}"
        )
    if non_permissive:
        errors.append(
            f"non-permissive dependency license(s): {', '.join(sorted(non_permissive))}"
        )

    stats = {
        "total_packages": len(packages),
        "workspace_members": len(ws_ids),
        "forbidden_crates": len(forbidden_crates),
        "non_permissive_licenses": len(non_permissive),
        "bad_workspace_licenses": len(bad_ws_license),
    }
    return errors, stats


def check_product_sources(repo_root: pathlib.Path) -> tuple[list[str], dict[str, Any]]:
    errors: list[str] = []
    spawns: list[str] = []
    provenance_hits: list[str] = []
    files_scanned = 0

    crates_dir = repo_root / "crates"
    for rs in sorted(crates_dir.rglob("*.rs")):
        rel = rs.relative_to(repo_root).as_posix()
        parts = rel.split("/")
        # Only scan product source trees under crates/<pkg>/src/**, excluding test modules.
        if len(parts) < 4 or parts[2] != "src":
            continue
        if rs.name == "tests.rs" or "/tests/" in rel:
            continue
        files_scanned += 1
        raw = rs.read_text(encoding="utf-8", errors="ignore")
        if FORBIDDEN_PROVENANCE_RE.search(raw):
            provenance_hits.append(rel)
        prod = strip_cfg_test_tail(raw)
        for lineno, line in enumerate(prod.splitlines(), start=1):
            code = strip_line_comments(line)
            m = FORBIDDEN_SPAWN_RE.search(code)
            if m:
                spawns.append(f"{rel}:{lineno}: {m.group(0)}")

    if spawns:
        errors.append(f"forbidden product subprocess spawn(s): {'; '.join(spawns)}")
    if provenance_hits:
        errors.append(
            f"forbidden clean-room provenance/copyleft header(s): {', '.join(provenance_hits)}"
        )

    stats = {
        "product_rs_files_scanned": files_scanned,
        "forbidden_spawns": len(spawns),
        "forbidden_provenance_hits": len(provenance_hits),
    }
    return errors, stats


def main() -> int:
    parser = argparse.ArgumentParser(description="arks v2.0 clean-room IP & license gate (G40)")
    parser.add_argument("--repo-root", default=".", help="Repository root directory")
    parser.add_argument("--receipt-out", default=None, help="Optional JSON receipt output path")
    args = parser.parse_args()

    repo_root = pathlib.Path(args.repo_root).resolve()
    meta_errors, meta_stats = check_cargo_metadata(repo_root)
    src_errors, src_stats = check_product_sources(repo_root)
    errors = meta_errors + src_errors

    status = "PASS" if not errors else "FAIL"
    report = {
        "gate": "v2.0-g40-cleanroom-ip-license",
        "sot": "arks-v2-nextgen-kinetic-architecture",
        "adr": "adr:root/20261129153000",
        "status": status,
        "ip_license_violations": len(errors),
        "cargo_metadata": meta_stats,
        "product_sources": src_stats,
        "errors": errors,
    }

    if args.receipt_out:
        out_path = pathlib.Path(args.receipt_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    if errors:
        print("FAIL: G40 clean-room IP & license gate failed:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(
        "PASS: G40 clean-room IP & license gate green "
        f"(packages={meta_stats.get('total_packages', 0)}, "
        f"ws_members={meta_stats.get('workspace_members', 0)}, "
        f"rs_scanned={src_stats.get('product_rs_files_scanned', 0)}, "
        "violations=0)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
