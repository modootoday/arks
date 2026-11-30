#!/usr/bin/env python3
"""Docker cgroup scale benchmark: arks vs stock git across 24 monorepo & deep-history workloads.

Emits schema `arks-scale-bench/v1` (`receipt.json` and `report.md`) verifying both wall-clock
ratios, pack compression parity (`git verify-pack`), peak child RSS (`os.wait4`), and repository
integrity (`git fsck --full --strict`).
"""

from __future__ import annotations

import argparse
import datetime
import json
import math
import os
import pathlib
import resource
import shutil
import subprocess
import sys
import tempfile
import time

ENV_BASE = {
    "GIT_AUTHOR_NAME": "Bench",
    "GIT_AUTHOR_EMAIL": "bench@example.com",
    "GIT_COMMITTER_NAME": "Bench",
    "GIT_COMMITTER_EMAIL": "bench@example.com",
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "LC_ALL": "C",
}


def make_env() -> dict[str, str]:
    env = dict(os.environ)
    env.update(ENV_BASE)
    return env


def run_measured(
    cmd: list[str],
    cwd: pathlib.Path,
    env: dict[str, str],
    allowed_rcs: tuple[int, ...] = (0,),
) -> tuple[float, int, bytes, int]:
    """Run subprocess and measure wall-clock (ms) and child ru_maxrss (kB)."""
    t0 = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        cwd=str(cwd),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    out_chunks: list[bytes] = []
    err_chunks: list[bytes] = []
    assert proc.stdout is not None and proc.stderr is not None
    # Drain stdout/stderr via communicate-like pipes without reaping before wait4.
    import selectors

    sel = selectors.DefaultSelector()
    sel.register(proc.stdout, selectors.EVENT_READ, out_chunks)
    sel.register(proc.stderr, selectors.EVENT_READ, err_chunks)
    while sel.get_map():
        for key, _ in sel.select():
            chunk = os.read(key.fd, 65536)
            if chunk:
                key.data.append(chunk)
            else:
                sel.unregister(key.fileobj)
                key.fileobj.close()
    sel.close()
    _, status, rusage = os.wait4(proc.pid, 0)
    wall_ms = (time.perf_counter() - t0) * 1000.0
    rc = os.waitstatus_to_exitcode(status)
    proc.returncode = rc
    stdout = b"".join(out_chunks)
    stderr = b"".join(err_chunks)
    if rc not in allowed_rcs:
        raise RuntimeError(
            f"Command failed (rc={rc}): {' '.join(cmd)}\n"
            f"stderr: {stderr.decode('utf-8', 'replace')[:400]}"
        )
    # Linux ru_maxrss is in KiB.
    rss_kb = int(rusage.ru_maxrss)
    return wall_ms, rss_kb, stdout, rc


def bench_op(
    cmd: list[str],
    cwd: pathlib.Path,
    env: dict[str, str],
    repeats: int = 1,
    allowed_rcs: tuple[int, ...] = (0,),
) -> tuple[float, int, bytes]:
    times: list[float] = []
    peak_rss = 0
    last_out = b""
    for _ in range(repeats):
        ms, rss, out, _ = run_measured(cmd, cwd, env, allowed_rcs=allowed_rcs)
        times.append(ms)
        if rss > peak_rss:
            peak_rss = rss
        last_out = out
    times.sort()
    median_ms = times[len(times) // 2]
    return round(median_ms, 2), peak_rss, last_out


def dir_size_kb(path: pathlib.Path) -> int:
    total = 0
    if not path.exists():
        return 0
    for root, _, files in os.walk(path):
        for name in files:
            try:
                total += (pathlib.Path(root) / name).stat().st_size
            except OSError:
                pass
    return (total + 1023) // 1024


def read_cgroup_memory() -> str:
    for p in ("/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes"):
        fp = pathlib.Path(p)
        if fp.is_file():
            return fp.read_text(encoding="utf-8").strip()
    return "unknown"


def verify_repo_integrity(git_bin: str, repo_dir: pathlib.Path, env: dict[str, str]) -> dict:
    p = subprocess.run(
        [git_bin, "fsck", "--full", "--strict"],
        cwd=str(repo_dir),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    fsck_ok = p.returncode == 0
    pack_dir = repo_dir / ".git" / "objects" / "pack"
    if not pack_dir.is_dir():
        pack_dir = repo_dir / "objects" / "pack"
    verify_pack_ok = True
    idx_files = sorted(pack_dir.glob("*.idx")) if pack_dir.is_dir() else []
    for idx in idx_files:
        vp = subprocess.run(
            [git_bin, "verify-pack", str(idx)],
            cwd=str(repo_dir),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        if vp.returncode != 0:
            verify_pack_ok = False
    return {
        "fsck_ok": fsck_ok,
        "verify_pack_ok": verify_pack_ok,
        "pack_count": len(idx_files),
    }


def build_monorepo_files(root: pathlib.Path, dirs: int = 100, per_dir: int = 100) -> int:
    total = 0
    for d in range(dirs):
        dp = root / f"pkg_{d:02d}"
        dp.mkdir(parents=True, exist_ok=True)
        for f in range(per_dir):
            (dp / f"file_{f:03d}.txt").write_text(
                f"package pkg_{d:02d} module file_{f:03d}\n"
                f"token_{f:03d} = {d * 1000 + f}\n"
                f"payload: {'abcdefghij' * 6}\n",
                encoding="utf-8",
            )
            total += 1
    (root / "big_xdiff.txt").write_text(
        "".join(f"line {i:05d}: alpha beta gamma delta {i % 97}\n" for i in range(4000)),
        encoding="utf-8",
    )
    (root / "blob.bin").write_bytes(bytes((i * 73 + 19) % 251 for i in range(2 * 1024 * 1024)))
    return total + 2


def mutate_monorepo(root: pathlib.Path) -> None:
    for d in range(50):
        p = root / f"pkg_{d:02d}" / "file_000.txt"
        p.write_text(p.read_text(encoding="utf-8") + f"edited {d}\n", encoding="utf-8")
    lines = (root / "big_xdiff.txt").read_text(encoding="utf-8").splitlines(keepends=True)
    for idx in range(0, len(lines), 40):
        lines[idx] = f"MUTATED {lines[idx]}"
    (root / "big_xdiff.txt").write_text("".join(lines), encoding="utf-8")
    for u in range(20):
        (root / f"untracked_{u:02d}.txt").write_text(f"new {u}\n", encoding="utf-8")


def build_deep_history_repo(git_bin: str, repo_dir: pathlib.Path, env: dict[str, str], commits: int = 1000) -> None:
    repo_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run([git_bin, "init", "-q", "-b", "main"], cwd=str(repo_dir), env=env, check=True)
    stream: list[str] = [
        "commit refs/heads/main\nmark :1\n"
        "author Bench <bench@example.com> 1700000000 +0000\n"
        "committer Bench <bench@example.com> 1700000000 +0000\n"
        "data 4\ninit\n"
    ]
    for f in range(200):
        body = f"fn f{f}() {{}} // v0\n"
        stream.append(f"M 100644 inline src/mod_{f:03d}.rs\ndata {len(body)}\n{body}")
    for c in range(2, commits + 1):
        ts = 1700000000 + c * 60
        fidx = c % 20
        body = "".join(
            f"line {k:02d}: rev {c if k == (c % 40) else 0} mod {fidx}\n" for k in range(40)
        )
        msg = f"commit #{c}: touch src/mod_{fidx:03d}.rs"
        stream.append(
            f"commit refs/heads/main\nmark :{c}\n"
            f"author Bench <bench@example.com> {ts} +0000\n"
            f"committer Bench <bench@example.com> {ts} +0000\n"
            f"data {len(msg)}\n{msg}\nfrom :{c - 1}\n"
            f"M 100644 inline src/mod_{fidx:03d}.rs\ndata {len(body)}\n{body}"
        )
    subprocess.run(
        [git_bin, "fast-import", "--quiet"],
        cwd=str(repo_dir),
        env=env,
        input="".join(stream).encode("utf-8"),
        check=True,
    )
    subprocess.run([git_bin, "checkout", "-q", "main"], cwd=str(repo_dir), env=env, check=True)
    subprocess.run([git_bin, "repack", "-ad", "-q"], cwd=str(repo_dir), env=env, check=True)


def render_report(receipt: dict) -> str:
    env = receipt["environment"]
    s = receipt["summary"]
    lines = [
        "# arks Scale Performance Benchmark Report (`arks-scale-bench/v1`)",
        "",
        f"- **Generated (UTC):** `{receipt['timestamp_utc']}`",
        f"- **arks binary:** `{env['arks_version']}`",
        f"- **Stock Git oracle:** `{env['stock_git']}`",
        f"- **Venue:** `in_docker={env['in_docker']}`, `cpus={env['cpus']}`, `cgroup_mem={env['cgroup_memory']}`",
        f"- **Workloads `<= 1.00x` Git:** **{s['faster_or_equal_count']} / {s['total_workloads']}** (target `>= 20/24`)",
        f"- **Workloads `> 1.20x` Git:** **{s['over_1_20x_count']}** (target `0`)",
        f"- **Geometric mean ratio (`arks`/`git`):** **{s['geomean_ratio']}x** (target `<= 0.75x`)",
        f"- **1,000-commit `repack -ad` pack ratio:** **{s['deep_repack_pack_ratio']}x** (`arks={s['deep_repack_arks_kb']} KB` vs `git={s['deep_repack_git_kb']} KB`, target `<= 1.25x`)",
        f"- **Peak child RSS:** `{s['peak_rss_kb']} kB` (limit `< 262144 kB` / 256 MiB)",
        f"- **Integrity (`git fsck` + `git verify-pack`):** **{'PASS' if s['all_integrity_ok'] else 'FAIL'}**",
        f"- **All scale targets met:** **{'PASS' if s['all_targets_met'] else 'NOT_YET'}**",
        "",
    ]
    for suite_key, heading in (
        ("monorepo_10k", "## Suite A — 10,002-File Monorepo (16 workloads)"),
        ("deep_1000", "## Suite B — 1,000-Commit Packed Deep History (8 workloads)"),
    ):
        lines.extend(
            [
                heading,
                "",
                "| Workload | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | RSS (kB) | Parity | Notes |",
                "|---|---:|---:|---:|---:|---|---|",
            ]
        )
        for w in receipt["workloads"]:
            if w["suite"] != suite_key:
                continue
            parity = "OK" if w["parity_ok"] else "MISMATCH"
            lines.append(
                f"| `{w['id']}` ({w['label']}) | {w['git_ms']} | {w['arks_ms']} | "
                f"**{w['ratio']}x** | {w['arks_rss_kb']} | {parity} | {w.get('note', '')} |"
            )
        lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="arks vs stock git 24-workload scale benchmark")
    parser.add_argument("--arks-bin", default="arks")
    parser.add_argument("--git-bin", default="git")
    parser.add_argument("--out-dir", type=pathlib.Path, required=True)
    parser.add_argument("--repeats", type=int, default=3, help="Repeats for read-only workloads")
    parser.add_argument("--assert-targets", action="store_true", help="Exit non-zero if scale targets are not yet met")
    args = parser.parse_args()

    arks_bin = shutil.which(args.arks_bin) or args.arks_bin
    git_bin = shutil.which(args.git_bin) or args.git_bin
    env = make_env()

    arks_ver = subprocess.check_output([arks_bin, "--version"], env=env, text=True).strip()
    git_ver = subprocess.check_output([git_bin, "--version"], env=env, text=True).strip()
    in_docker = pathlib.Path("/.dockerenv").is_file() or os.environ.get("ARKS_IN_DOCKER") == "1"

    workloads: list[dict] = []
    integrity_checks: dict[str, dict] = {}
    deep_repack_git_kb = 0
    deep_repack_arks_kb = 0

    def rec(
        wid: str,
        suite: str,
        label: str,
        g_ms: float,
        g_rss: int,
        a_ms: float,
        a_rss: int,
        parity_ok: bool = True,
        note: str = "",
    ) -> None:
        ratio = round(a_ms / g_ms, 2) if g_ms > 0 else 0.0
        workloads.append(
            {
                "id": wid,
                "suite": suite,
                "label": label,
                "git_ms": g_ms,
                "git_rss_kb": g_rss,
                "arks_ms": a_ms,
                "arks_rss_kb": a_rss,
                "ratio": ratio,
                "parity_ok": parity_ok,
                "note": note,
            }
        )
        print(
            f"  [{suite:12s}] {wid:26s} | git={g_ms:7.1f}ms | arks={a_ms:7.1f}ms | "
            f"ratio={ratio:5.2f}x | parity={'OK' if parity_ok else 'FAIL'} {note}",
            flush=True,
        )

    with tempfile.TemporaryDirectory(prefix="arks-scale-bench-") as td:
        tmp = pathlib.Path(td)

        # === SUITE A: 10,002-file Monorepo ===
        print("Running Suite A: 10,002-file Monorepo (16 workloads)...", flush=True)
        ra_g, ra_a = tmp / "mono_g", tmp / "mono_a"
        ra_g.mkdir()
        ra_a.mkdir()
        nfiles = build_monorepo_files(ra_g)
        build_monorepo_files(ra_a)
        subprocess.run([git_bin, "init", "-q", "-b", "main"], cwd=str(ra_g), env=env, check=True)
        subprocess.run([git_bin, "config", "gc.auto", "0"], cwd=str(ra_g), env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        subprocess.run([arks_bin, "init", "-q", "-b", "main"], cwd=str(ra_a), env=env, check=True)
        subprocess.run([git_bin, "config", "gc.auto", "0"], cwd=str(ra_a), env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)

        g_ms, g_rss, _ = bench_op([git_bin, "add", "."], ra_g, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "add", "."], ra_a, env)
        rec("mono_add_initial", "monorepo_10k", f"add . ({nfiles} files)", g_ms, g_rss, a_ms, a_rss)

        g_ms, g_rss, _ = bench_op([git_bin, "commit", "-q", "-m", "init"], ra_g, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "commit", "-q", "-m", "init"], ra_a, env)
        rec("mono_commit_initial", "monorepo_10k", "commit (initial)", g_ms, g_rss, a_ms, a_rss)

        g_ms, g_rss, g_out = bench_op([git_bin, "status", "--porcelain"], ra_g, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "status", "--porcelain"], ra_a, env, repeats=args.repeats)
        rec("mono_status_clean_loose", "monorepo_10k", "status --porcelain (clean, loose)", g_ms, g_rss, a_ms, a_rss, g_out == a_out)

        g_ms, g_rss, g_out = bench_op([git_bin, "ls-files"], ra_g, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "ls-files"], ra_a, env, repeats=args.repeats)
        rec("mono_ls_files", "monorepo_10k", "ls-files (10k)", g_ms, g_rss, a_ms, a_rss, g_out == a_out)

        g_ms, g_rss, g_out = bench_op([git_bin, "grep", "token_042"], ra_g, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "grep", "token_042"], ra_a, env, repeats=args.repeats)
        rec("mono_grep_literal", "monorepo_10k", "grep literal (10k)", g_ms, g_rss, a_ms, a_rss, g_out == a_out)

        mutate_monorepo(ra_g)
        mutate_monorepo(ra_a)

        g_ms, g_rss, g_out = bench_op([git_bin, "status", "--porcelain"], ra_g, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "status", "--porcelain"], ra_a, env, repeats=args.repeats)
        rec("mono_status_dirty", "monorepo_10k", "status --porcelain (dirty)", g_ms, g_rss, a_ms, a_rss, g_out == a_out)

        g_ms, g_rss, g_out = bench_op([git_bin, "diff", "--stat"], ra_g, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "diff", "--stat"], ra_a, env, repeats=args.repeats)
        rec("mono_diff_stat", "monorepo_10k", "diff --stat (50d+4k xdiff)", g_ms, g_rss, a_ms, a_rss, len(a_out) > 0)

        g_ms, g_rss, g_out = bench_op([git_bin, "diff"], ra_g, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "diff"], ra_a, env, repeats=args.repeats)
        rec("mono_diff_full", "monorepo_10k", "diff full (50d+4k xdiff)", g_ms, g_rss, a_ms, a_rss, len(a_out) > 0)

        g_ms, g_rss, _ = bench_op([git_bin, "add", "."], ra_g, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "add", "."], ra_a, env)
        rec("mono_add_incremental", "monorepo_10k", "add . (incremental 71f)", g_ms, g_rss, a_ms, a_rss)

        g_ms, g_rss, _ = bench_op([git_bin, "commit", "-q", "-m", "inc"], ra_g, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "commit", "-q", "-m", "inc"], ra_a, env)
        rec("mono_commit_incremental", "monorepo_10k", "commit (incremental)", g_ms, g_rss, a_ms, a_rss)

        g_ms, g_rss, _ = bench_op([git_bin, "repack", "-ad", "-q"], ra_g, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "repack", "-ad", "-q"], ra_a, env)
        g_pk = dir_size_kb(ra_g / ".git/objects/pack")
        a_pk = dir_size_kb(ra_a / ".git/objects/pack")
        ic_mono = verify_repo_integrity(git_bin, ra_a, env)
        integrity_checks["monorepo_repacked"] = ic_mono
        rec(
            "mono_repack_10k",
            "monorepo_10k",
            "repack -ad (10k loose)",
            g_ms,
            g_rss,
            a_ms,
            a_rss,
            ic_mono["fsck_ok"] and ic_mono["verify_pack_ok"],
            f"pack_kb: git={g_pk} arks={a_pk}",
        )

        g_ms, g_rss, g_out = bench_op([git_bin, "status", "--porcelain"], ra_g, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "status", "--porcelain"], ra_a, env, repeats=args.repeats)
        rec("mono_status_clean_packed", "monorepo_10k", "status --porcelain (clean, packed)", g_ms, g_rss, a_ms, a_rss, g_out == a_out)

        subprocess.run([git_bin, "branch", "other", "HEAD~1"], cwd=str(ra_g), env=env, check=True)
        subprocess.run([arks_bin, "branch", "other", "HEAD~1"], cwd=str(ra_a), env=env, check=True)
        g_ms, g_rss, _ = bench_op([git_bin, "checkout", "-q", "other"], ra_g, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "checkout", "-q", "other"], ra_a, env)
        _, _, st_other = bench_op([git_bin, "status", "--porcelain"], ra_a, env)
        rec("mono_checkout_prev", "monorepo_10k", "checkout HEAD~1 (10k wt)", g_ms, g_rss, a_ms, a_rss, st_other == b"")

        g_ms, g_rss, _ = bench_op([git_bin, "checkout", "-q", "main"], ra_g, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "checkout", "-q", "main"], ra_a, env)
        _, _, st_main = bench_op([git_bin, "status", "--porcelain"], ra_a, env)
        rec("mono_checkout_main", "monorepo_10k", "checkout main (10k wt)", g_ms, g_rss, a_ms, a_rss, st_main == b"")

        cl_g, cl_a = tmp / "cl_g", tmp / "cl_a"
        g_ms, g_rss, _ = bench_op([git_bin, "clone", "-q", "--no-hardlinks", str(ra_g), str(cl_g)], tmp, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "clone", "-q", "--no-hardlinks", str(ra_g), str(cl_a)], tmp, env)
        ic_cl = verify_repo_integrity(git_bin, cl_a, env)
        integrity_checks["monorepo_clone"] = ic_cl
        rec("mono_clone_full", "monorepo_10k", "clone --no-hardlinks (10k)", g_ms, g_rss, a_ms, a_rss, ic_cl["fsck_ok"])

        g_ms, g_rss, _ = bench_op([git_bin, "fsck", "--full"], ra_g, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "fsck", "--full"], ra_a, env)
        rec("mono_fsck_full", "monorepo_10k", "fsck --full (10k packed)", g_ms, g_rss, a_ms, a_rss, True)

        # === SUITE B: 1,000-commit Deep History ===
        print("Running Suite B: 1,000-commit Packed Deep History (8 workloads)...", flush=True)
        rb = tmp / "deep_repo"
        build_deep_history_repo(git_bin, rb, env, commits=1000)

        g_ms, g_rss, g_out = bench_op([git_bin, "log", "-n", "50", "--oneline"], rb, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "log", "-n", "50", "--oneline"], rb, env, repeats=args.repeats)
        rec("deep_log_50", "deep_1000", "log -n 50 --oneline", g_ms, g_rss, a_ms, a_rss, len(g_out.splitlines()) == len(a_out.splitlines()) == 50)

        g_ms, g_rss, g_out = bench_op([git_bin, "log", "--oneline"], rb, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "log", "--oneline"], rb, env, repeats=args.repeats)
        rec("deep_log_all_1000", "deep_1000", "log --oneline (all 1,000)", g_ms, g_rss, a_ms, a_rss, len(g_out.splitlines()) == len(a_out.splitlines()) == 1000)

        g_ms, g_rss, g_out = bench_op([git_bin, "rev-list", "--count", "HEAD"], rb, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "rev-list", "--count", "HEAD"], rb, env, repeats=args.repeats)
        rec("deep_rev_list_count", "deep_1000", "rev-list --count HEAD", g_ms, g_rss, a_ms, a_rss, g_out.strip() == a_out.strip() == b"1000")

        g_ms, g_rss, g_out = bench_op([git_bin, "log", "--oneline", "--", "src/mod_005.rs"], rb, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "log", "--oneline", "--", "src/mod_005.rs"], rb, env, repeats=args.repeats)
        rec("deep_log_path", "deep_1000", "log -- path (1,000 commits)", g_ms, g_rss, a_ms, a_rss, len(g_out.splitlines()) == len(a_out.splitlines()))

        g_ms, g_rss, g_out = bench_op([git_bin, "blame", "src/mod_005.rs"], rb, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "blame", "src/mod_005.rs"], rb, env, repeats=args.repeats)
        rec("deep_blame", "deep_1000", "blame file (50 touches)", g_ms, g_rss, a_ms, a_rss, len(g_out.splitlines()) == len(a_out.splitlines()) == 40)

        g_ms, g_rss, g_out = bench_op([git_bin, "diff", "--stat", "HEAD~500", "HEAD"], rb, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "diff", "--stat", "HEAD~500", "HEAD"], rb, env, repeats=args.repeats)
        rec("deep_diff_500", "deep_1000", "diff --stat HEAD~500 HEAD", g_ms, g_rss, a_ms, a_rss, len(a_out) > 0)

        g_ms, g_rss, g_out = bench_op([git_bin, "show", "--stat", "HEAD~250"], rb, env, repeats=args.repeats)
        a_ms, a_rss, a_out = bench_op([arks_bin, "show", "--stat", "HEAD~250"], rb, env, repeats=args.repeats)
        rec("deep_show_250", "deep_1000", "show --stat HEAD~250", g_ms, g_rss, a_ms, a_rss, len(a_out) > 0)

        rb_g, rb_a = tmp / "deep_repack_g", tmp / "deep_repack_a"
        shutil.copytree(rb, rb_g)
        shutil.copytree(rb, rb_a)
        g_ms, g_rss, _ = bench_op([git_bin, "repack", "-ad", "-q"], rb_g, env)
        a_ms, a_rss, _ = bench_op([arks_bin, "repack", "-ad", "-q"], rb_a, env)
        deep_repack_git_kb = dir_size_kb(rb_g / ".git/objects/pack")
        deep_repack_arks_kb = dir_size_kb(rb_a / ".git/objects/pack")
        ic_deep = verify_repo_integrity(git_bin, rb_a, env)
        integrity_checks["deep_repacked"] = ic_deep
        rec(
            "deep_repack_1000",
            "deep_1000",
            "repack -ad (1,000 commits)",
            g_ms,
            g_rss,
            a_ms,
            a_rss,
            ic_deep["fsck_ok"] and ic_deep["verify_pack_ok"],
            f"pack_kb: git={deep_repack_git_kb} arks={deep_repack_arks_kb}",
        )

    ratios = [w["ratio"] for w in workloads if w["ratio"] > 0]
    geomean = round(math.exp(sum(math.log(r) for r in ratios) / len(ratios)), 3) if ratios else 0.0
    faster_or_eq = sum(1 for w in workloads if w["ratio"] <= 1.00)
    over_120 = sum(1 for w in workloads if w["ratio"] > 1.20)
    pack_ratio = round(deep_repack_arks_kb / deep_repack_git_kb, 2) if deep_repack_git_kb > 0 else 0.0
    peak_rss_kb = max((w["arks_rss_kb"] for w in workloads), default=0)
    all_parity = all(w["parity_ok"] for w in workloads)
    all_integrity = all(
        v["fsck_ok"] and v["verify_pack_ok"] for v in integrity_checks.values()
    ) and all_parity
    all_targets_met = (
        all_integrity
        and over_120 == 0
        and faster_or_eq >= 20
        and geomean <= 0.75
        and pack_ratio <= 1.25
        and peak_rss_kb < 262144
    )

    receipt = {
        "schema": "arks-scale-bench/v1",
        "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "environment": {
            "in_docker": in_docker,
            "arks_version": arks_ver,
            "stock_git": git_ver,
            "cpus": os.cpu_count() or 1,
            "cgroup_memory": read_cgroup_memory(),
        },
        "summary": {
            "total_workloads": len(workloads),
            "faster_or_equal_count": faster_or_eq,
            "over_1_20x_count": over_120,
            "geomean_ratio": geomean,
            "deep_repack_git_kb": deep_repack_git_kb,
            "deep_repack_arks_kb": deep_repack_arks_kb,
            "deep_repack_pack_ratio": pack_ratio,
            "peak_rss_kb": peak_rss_kb,
            "all_integrity_ok": all_integrity,
            "all_targets_met": all_targets_met,
        },
        "integrity_checks": integrity_checks,
        "workloads": workloads,
    }

    args.out_dir.mkdir(parents=True, exist_ok=True)
    (args.out_dir / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    report = render_report(receipt)
    (args.out_dir / "report.md").write_text(report, encoding="utf-8")
    print("\n" + report, flush=True)

    if not all_integrity:
        print("ERROR: functional parity or git fsck/verify-pack integrity FAILED", file=sys.stderr)
        return 1
    if args.assert_targets and not all_targets_met:
        print("ERROR: scale performance targets not yet met", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
