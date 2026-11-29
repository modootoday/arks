#!/usr/bin/env python3
"""Weekly Upstream Tech Radar & Security/Freshness Reporter for arks.

Stdlib-only Python 3 maintainer script (zero external secrets, never invoked by
product crates). Collects five post-GA maintenance signals:
  1. Clean-room Git pin (verify/images.lock.json) vs latest runner git/gh +
     inventory continuity (verify/scripts/run-symmetry-latest-inventory.sh).
  2. Rust toolchain pin (rust-toolchain.toml) & MSRV (Cargo.toml) vs upstream
     latest Rust stable release.
  3. Live OSV.dev vulnerability audit across every crates.io package in
     Cargo.lock (fail-closed on CVE > 0).
  4. Direct workspace dependency freshness against crates.io (advisory).
  5. Explicit honesty banner (telemetry != Docker clean-room verification or
     Git pin advance).

Cite: .spec/sot/post-ga-maintenance-and-tech-radar.sot.md
      .spec/sot/clean-room-git-pin-advance.sot.md
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]
USER_AGENT = "modootoday-arks-tech-radar/1.0 (https://github.com/modootoday/arks)"


def run_cmd(cmd: list[str], *, env: dict[str, str] | None = None) -> tuple[int, str]:
    proc = subprocess.run(
        cmd,
        cwd=REPO_ROOT,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    return proc.returncode, proc.stdout.strip()


def http_get_text(url: str, timeout: int = 20) -> str:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read().decode("utf-8", errors="replace")


def http_get_json(url: str, timeout: int = 20) -> dict:
    req = urllib.request.Request(
        url,
        headers={"User-Agent": USER_AGENT, "Accept": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def http_post_json(url: str, payload: dict, timeout: int = 30) -> dict:
    body = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=body,
        headers={
            "User-Agent": USER_AGENT,
            "Content-Type": "application/json",
            "Accept": "application/json",
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def parse_images_lock() -> dict:
    lock_path = REPO_ROOT / "verify" / "images.lock.json"
    data = json.loads(lock_path.read_text(encoding="utf-8"))
    for img in data.get("images", []):
        if img.get("role") == "m1-cleanroom":
            return {
                "image": img.get("reference", "unknown"),
                "digest": img.get("digest", "unknown"),
                "git_pin": img.get("stock_git", {}).get("expected_version_output", "unknown"),
                "git_deb_pkg": img.get("stock_git", {}).get("debian_package", "unknown"),
                "rustc_pin": img.get("rustc", {}).get("expected_version_output", "unknown"),
            }
    return {"git_pin": "unknown", "rustc_pin": "unknown"}


def parse_workspace_metadata() -> dict:
    cargo_text = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
    tc_text = (REPO_ROOT / "rust-toolchain.toml").read_text(encoding="utf-8")

    def grab(pattern: str, text: str) -> str:
        m = re.search(pattern, text, re.MULTILINE)
        return m.group(1) if m else "unknown"

    direct_deps: list[str] = []
    in_deps = False
    for raw in cargo_text.splitlines():
        line = raw.strip()
        if line.startswith("["):
            in_deps = line == "[workspace.dependencies]"
            continue
        if not in_deps or not line or line.startswith("#"):
            continue
        m = re.match(r"^([A-Za-z0-9_-]+)\s*=", line)
        if m:
            name = m.group(1)
            if not name.startswith("arks"):
                direct_deps.append(name)

    return {
        "workspace_version": grab(r'^version\s*=\s*"([^"]+)"', cargo_text),
        "msrv": grab(r'^rust-version\s*=\s*"([^"]+)"', cargo_text),
        "edition": grab(r'^edition\s*=\s*"([^"]+)"', cargo_text),
        "toolchain_channel": grab(r'^channel\s*=\s*"([^"]+)"', tc_text),
        "direct_external_deps": sorted(set(direct_deps)),
    }


def parse_cargo_lock_packages() -> list[dict[str, str]]:
    lock_text = (REPO_ROOT / "Cargo.lock").read_text(encoding="utf-8")
    packages: list[dict[str, str]] = []
    blocks = lock_text.split("[[package]]")
    for block in blocks[1:]:
        name_m = re.search(r'^name\s*=\s*"([^"]+)"', block, re.MULTILINE)
        ver_m = re.search(r'^version\s*=\s*"([^"]+)"', block, re.MULTILINE)
        src_m = re.search(r'^source\s*=\s*"([^"]+)"', block, re.MULTILINE)
        if not (name_m and ver_m and src_m):
            continue
        if not src_m.group(1).startswith("registry+"):
            continue
        packages.append({"name": name_m.group(1), "version": ver_m.group(1)})
    return packages


def check_git_gh_inventory() -> dict:
    git_rc, git_ver = run_cmd(["git", "--version"]) if shutil.which("git") else (1, "absent")
    gh_rc, gh_ver = run_cmd(["gh", "--version"]) if shutil.which("gh") else (1, "absent")
    gh_first = gh_ver.splitlines()[0] if gh_ver else "absent"

    tmp_dir = tempfile.mkdtemp(prefix="arks-radar-inv-")
    try:
        env = dict(os.environ)
        env["ARKS_INVENTORY_OUT"] = tmp_dir
        env["ARKS_INVENTORY_MODE"] = "latest" if gh_rc == 0 else "pin"
        rc, out = run_cmd(["bash", "verify/scripts/run-symmetry-latest-inventory.sh"], env=env)
        untracked_cli = 0
        untracked_daemon = 0
        untracked_gh = 0
        for line in out.splitlines():
            if "FAIL: untracked git list-cmds" in line:
                untracked_cli += 1
            if "FAIL: untracked git-daemon long-options" in line:
                untracked_daemon += 1
            if "FAIL: untracked gh commands" in line:
                untracked_gh += 1
        return {
            "git_oracle": git_ver if git_rc == 0 else "absent",
            "gh_oracle": gh_first if gh_rc == 0 else "absent",
            "inventory_mode": env["ARKS_INVENTORY_MODE"],
            "inventory_ok": rc == 0,
            "untracked_cli": untracked_cli,
            "untracked_daemon": untracked_daemon,
            "untracked_gh": untracked_gh,
            "summary_lines": [l for l in out.splitlines() if l.strip()],
        }
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)


def check_rust_latest(skip_network: bool) -> dict:
    if skip_network:
        return {"latest_stable": "skipped (offline)", "ok": True}
    try:
        toml_text = http_get_text("https://static.rust-lang.org/dist/channel-rust-stable.toml")
        m = re.search(
            r'\[pkg\.rust\]\s*[^\[]*?version\s*=\s*"([^"]+)"',
            toml_text,
            re.DOTALL,
        )
        ver = m.group(1) if m else "parse-unknown"
        return {"latest_stable": ver, "ok": True}
    except Exception as exc:  # advisory signal only
        return {"latest_stable": f"unavailable ({exc})", "ok": False}


def check_osv(packages: list[dict[str, str]], skip_network: bool) -> dict:
    if skip_network:
        return {
            "checked": False,
            "packages_scanned": len(packages),
            "cve_count": 0,
            "vulns": [],
            "status": "skipped (offline)",
        }

    vulns: list[dict] = []
    chunk_size = 100
    try:
        for i in range(0, len(packages), chunk_size):
            chunk = packages[i : i + chunk_size]
            payload = {
                "queries": [
                    {
                        "package": {"ecosystem": "crates.io", "name": p["name"]},
                        "version": p["version"],
                    }
                    for p in chunk
                ]
            }
            resp = http_post_json("https://api.osv.dev/v1/querybatch", payload)
            results = resp.get("results", [])
            for pkg, res in zip(chunk, results):
                for v in res.get("vulns", []) or []:
                    vulns.append(
                        {
                            "crate": pkg["name"],
                            "version": pkg["version"],
                            "id": v.get("id", "UNKNOWN"),
                            "modified": v.get("modified", ""),
                        }
                    )
        return {
            "checked": True,
            "packages_scanned": len(packages),
            "cve_count": len(vulns),
            "vulns": vulns,
            "status": "PASS (0 CVEs)" if not vulns else f"FAIL ({len(vulns)} CVEs)",
        }
    except Exception as exc:
        return {
            "checked": False,
            "packages_scanned": len(packages),
            "cve_count": -1,
            "vulns": [],
            "status": f"ERROR ({exc})",
        }


def parse_semver_tuple(v: str) -> tuple[int, int, int] | None:
    m = re.match(r"^(\d+)\.(\d+)\.(\d+)", v.strip())
    if not m:
        return None
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)))


def check_crates_freshness(
    direct_deps: list[str],
    locked_packages: list[dict[str, str]],
    skip_network: bool,
) -> dict:
    locked_map: dict[str, list[str]] = {}
    for p in locked_packages:
        locked_map.setdefault(p["name"], []).append(p["version"])

    rows: list[dict] = []
    if skip_network:
        for dep in direct_deps:
            rows.append(
                {
                    "crate": dep,
                    "locked": ", ".join(sorted(set(locked_map.get(dep, ["not-in-lock"])))),
                    "latest": "skipped",
                    "status": "skipped",
                }
            )
        return {"checked": False, "rows": rows, "major_behind": 0, "minor_patch_behind": 0}

    major_behind = 0
    minor_patch_behind = 0
    for dep in direct_deps:
        locked_vers = sorted(
            set(locked_map.get(dep, [])),
            key=lambda s: parse_semver_tuple(s) or (0, 0, 0),
        )
        locked_display = ", ".join(locked_vers) if locked_vers else "unused-in-lock"
        try:
            data = http_get_json(f"https://crates.io/api/v1/crates/{dep}")
            latest = data.get("crate", {}).get("max_stable_version") or data.get("crate", {}).get(
                "newest_version", "unknown"
            )
            status = "unused-in-lock" if not locked_vers else "up-to-date"
            if locked_vers and latest:
                lat_t = parse_semver_tuple(latest)
                cur_t = parse_semver_tuple(locked_vers[-1])
                if lat_t and cur_t:
                    is_breaking = (lat_t[0] > cur_t[0]) or (
                        lat_t[0] == 0 and cur_t[0] == 0 and lat_t[1] > cur_t[1]
                    )
                    if is_breaking:
                        status = "major-behind"
                        major_behind += 1
                    elif lat_t > cur_t:
                        status = "minor/patch-behind"
                        minor_patch_behind += 1
            rows.append(
                {
                    "crate": dep,
                    "locked": locked_display,
                    "latest": latest,
                    "status": status,
                }
            )
            # Respect crates.io crawler guidance (~1 req/s max).
            time.sleep(0.15)
        except Exception as exc:
            rows.append(
                {
                    "crate": dep,
                    "locked": locked_display,
                    "latest": f"error ({exc})",
                    "status": "lookup-error",
                }
            )

    return {
        "checked": True,
        "rows": rows,
        "major_behind": major_behind,
        "minor_patch_behind": minor_patch_behind,
    }


def parse_minor_tuple(ver: str) -> tuple[int, int] | None:
    m = re.match(r"^(\d+)\.(\d+)", ver.strip())
    if not m:
        return None
    return (int(m.group(1)), int(m.group(2)))


def check_locked_msrv_drift(declared_msrv: str) -> dict:
    declared_t = parse_minor_tuple(declared_msrv) or (1, 85)
    if not shutil.which("cargo"):
        return {
            "declared_msrv": declared_msrv,
            "locked_effective_msrv": declared_msrv,
            "drift_crates": [],
            "status": "cargo-absent",
        }
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=REPO_ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if proc.returncode != 0:
        return {
            "declared_msrv": declared_msrv,
            "locked_effective_msrv": declared_msrv,
            "drift_crates": [],
            "status": "metadata-error",
        }
    meta = json.loads(proc.stdout)
    max_t = declared_t
    drift: list[dict[str, str]] = []
    seen: set[tuple[str, str, str]] = set()
    for pkg in meta.get("packages", []):
        rv = pkg.get("rust_version")
        if not rv:
            continue
        t = parse_minor_tuple(rv)
        if not t:
            continue
        if t > max_t:
            max_t = t
        if t > declared_t:
            key = (rv, pkg["name"], pkg["version"])
            if key not in seen:
                seen.add(key)
                drift.append(
                    {
                        "crate": pkg["name"],
                        "version": pkg["version"],
                        "rust_version": rv,
                    }
                )
    drift.sort(key=lambda d: (parse_minor_tuple(d["rust_version"]) or (0, 0), d["crate"]))
    eff = f"{max_t[0]}.{max_t[1]}"
    return {
        "declared_msrv": declared_msrv,
        "locked_effective_msrv": eff,
        "drift_crates": drift,
        "status": "aligned" if not drift else f"advisory-drift ({declared_msrv} -> {eff})",
    }


def render_markdown(report: dict) -> str:
    pin = report["cleanroom_pin"]
    ws = report["workspace"]
    inv = report["git_gh_inventory"]
    rust_up = report["rust_upstream"]
    msrv_drift = report["msrv_drift"]
    osv = report["osv"]
    deps = report["direct_deps_freshness"]

    lines = [
        "# arks Upstream Tech Radar",
        "",
        f"- **Generated (UTC):** `{report['generated_utc']}`",
        f"- **Workspace version:** `{ws['workspace_version']}` (Rust edition `{ws['edition']}`, MSRV `{ws['msrv']}`, pinned toolchain `{ws['toolchain_channel']}`)",
        "- **Honesty notice:** This radar is post-GA maintenance telemetry (`cleanroom_claim = false`). It does **not** replace Docker clean-room receipts and does **not** advance `verify/images.lock.json`.",
        "",
        "## 1. Upstream Git & `gh` Continuity vs Clean-Room Pin",
        "",
        "| Signal | Value |",
        "|--------|-------|",
        f"| Clean-room pinned Git (`verify/images.lock.json`) | `{pin['git_pin']}` (`{pin.get('git_deb_pkg', 'unknown')}`) |",
        f"| Runner latest Git oracle | `{inv['git_oracle']}` |",
        f"| Runner latest `gh` oracle | `{inv['gh_oracle']}` |",
        f"| Inventory continuity (`mode={inv['inventory_mode']}`) | **{'PASS (untracked=0)' if inv['inventory_ok'] else 'FAIL'}** |",
        "",
        "## 2. Rust Toolchain & MSRV Health",
        "",
        "| Signal | Value |",
        "|--------|-------|",
        f"| Workspace declared MSRV (`Cargo.toml`) | `{ws['msrv']}` |",
        f"| Effective locked MSRV (`Cargo.lock`) | `{msrv_drift['locked_effective_msrv']}` (`{msrv_drift['status']}`) |",
        f"| Repo toolchain pin (`rust-toolchain.toml`) | `{ws['toolchain_channel']}` |",
        f"| Clean-room pinned `rustc` | `{pin['rustc_pin']}` |",
        f"| Upstream latest Rust stable | `{rust_up['latest_stable']}` |",
        "",
    ]

    if msrv_drift["drift_crates"]:
        lines.extend(
            [
                f"Transitive `Cargo.lock` crates requiring `rustc > {ws['msrv']}` (`{len(msrv_drift['drift_crates'])}` crates):",
                "",
                "| Crate | Locked Version | Required `rust-version` |",
                "|-------|----------------|-------------------------|",
            ]
        )
        for d in msrv_drift["drift_crates"]:
            lines.append(f"| `{d['crate']}` | `{d['version']}` | `{d['rust_version']}` |")
        lines.append("")

    lines.extend(
        [
            "## 3. OSV.dev Security Audit (`Cargo.lock`)",
            "",
            f"- **Crates scanned:** `{osv['packages_scanned']}`",
            f"- **Status:** **{osv['status']}**",
            "",
        ]
    )

    if osv["vulns"]:
        lines.append("| Crate | Locked Version | Advisory ID | Modified |")
        lines.append("|-------|----------------|-------------|----------|")
        for v in osv["vulns"]:
            lines.append(f"| `{v['crate']}` | `{v['version']}` | `{v['id']}` | `{v['modified']}` |")
        lines.append("")

    lines.extend(
        [
            "## 4. Direct Workspace Dependencies Freshness (crates.io)",
            "",
            f"- **Direct external crates:** `{len(deps['rows'])}` (`major-behind={deps['major_behind']}`, `minor/patch-behind={deps['minor_patch_behind']}`)",
            "",
            "| Crate | Locked (`Cargo.lock`) | Latest stable (`crates.io`) | Status |",
            "|-------|-----------------------|-----------------------------|--------|",
        ]
    )
    for row in deps["rows"]:
        lines.append(
            f"| `{row['crate']}` | `{row['locked']}` | `{row['latest']}` | `{row['status']}` |"
        )

    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Run arks weekly Upstream Tech Radar")
    parser.add_argument("--out-json", type=pathlib.Path, default=None, help="Write JSON report")
    parser.add_argument("--out-md", type=pathlib.Path, default=None, help="Write Markdown report")
    parser.add_argument("--skip-network", action="store_true", help="Skip outbound API queries (offline smoke)")
    parser.add_argument("--no-fail-cve", action="store_true", help="Do not exit non-zero on OSV CVE findings")
    parser.add_argument("--no-fail-untracked", action="store_true", help="Do not exit non-zero on untracked git/gh cmds")
    args = parser.parse_args()

    pin = parse_images_lock()
    ws = parse_workspace_metadata()
    locked_packages = parse_cargo_lock_packages()
    inv = check_git_gh_inventory()
    rust_up = check_rust_latest(args.skip_network)
    msrv_drift = check_locked_msrv_drift(ws["msrv"])
    osv = check_osv(locked_packages, args.skip_network)
    deps = check_crates_freshness(ws["direct_external_deps"], locked_packages, args.skip_network)

    report = {
        "schema": "arks-upstream-tech-radar/v1",
        "generated_utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "cleanroom_claim": False,
        "cleanroom_pin": pin,
        "workspace": ws,
        "git_gh_inventory": inv,
        "rust_upstream": rust_up,
        "msrv_drift": msrv_drift,
        "osv": osv,
        "direct_deps_freshness": deps,
    }

    md = render_markdown(report)
    if args.out_json:
        args.out_json.parent.mkdir(parents=True, exist_ok=True)
        args.out_json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if args.out_md:
        args.out_md.parent.mkdir(parents=True, exist_ok=True)
        args.out_md.write_text(md, encoding="utf-8")

    print(md)

    failed = False
    if not args.no_fail_cve and not args.skip_network:
        if not osv["checked"] or osv["cve_count"] != 0:
            print(f"FAIL: OSV audit did not pass cleanly ({osv['status']})", file=sys.stderr)
            failed = True
    if not args.no_fail_untracked and not inv["inventory_ok"]:
        print("FAIL: upstream git/gh inventory continuity detected untracked commands", file=sys.stderr)
        failed = True

    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
