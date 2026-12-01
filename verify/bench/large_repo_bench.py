#!/usr/bin/env python3
"""Large-repository benchmark harness comparing arks vs stock git.

Supports either an operator-supplied real repository (--repo <path>, e.g.
linux / rust / chromium) or a generated synthetic monorepo topology
(--synthetic-files N --synthetic-commits M).

Benchmarks:
  1. status (--porcelain)
  2. log -n 50 --oneline
  3. rev-list --count HEAD
  4. blame <file>
  5. show --stat HEAD
  6. repack -ad (wall time, peak RSS, and resulting .pack size in bytes)
  7. sparse-checkout set --cone --sparse-index <dir> + status (--porcelain)
  8. multi-pack-index write + cat-file --batch-check lookup

Measures wall-clock median (ms), true peak RSS (via /usr/bin/time -v when
available, otherwise per-child wait4 / resource.getrusage), pack size (bytes),
and arks / git ratios. Pure Python 3 standard library only.
"""

from __future__ import annotations

import argparse
import datetime
import json
import math
import os
import pathlib
import re
import resource
import selectors
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Any

SCHEMA_VERSION = "arks-large-repo-bench/v1"

ENV_BASE = {
    "GIT_AUTHOR_NAME": "Arks Bench",
    "GIT_AUTHOR_EMAIL": "bench@example.com",
    "GIT_COMMITTER_NAME": "Arks Bench",
    "GIT_COMMITTER_EMAIL": "bench@example.com",
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_OPTIONAL_LOCKS": "0",
    "LC_ALL": "C",
}

MAX_RSS_RE = re.compile(r"Maximum resident set size \(kbytes\):\s*(\d+)")


def make_env() -> dict[str, str]:
    env = dict(os.environ)
    env.update(ENV_BASE)
    return env


def detect_time_binary() -> str | None:
    candidate = "/usr/bin/time"
    if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
        return candidate
    found = shutil.which("time")
    if found and os.path.isfile(found) and os.access(found, os.X_OK):
        return found
    return None


def detect_arks_binary() -> str:
    repo_root = pathlib.Path(__file__).resolve().parents[2]
    for rel in ("target/release/arks", "target/debug/arks"):
        cand = repo_root / rel
        if cand.is_file() and os.access(cand, os.X_OK):
            return str(cand)
    found = shutil.which("arks")
    if found:
        return found
    return str(repo_root / "target/release/arks")


def parse_gnu_time_rss_kb(path: pathlib.Path) -> int | None:
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    m = MAX_RSS_RE.search(text)
    if not m:
        return None
    return int(m.group(1))


def measure_once(
    cmd: list[str],
    cwd: pathlib.Path,
    env: dict[str, str],
    time_bin: str | None,
    stdin_bytes: bytes | None = None,
    allowed_rcs: tuple[int, ...] = (0,),
) -> tuple[float, int, str, bytes]:
    """Run one command and return (wall_ms, peak_rss_kb, rss_method, stdout)."""
    if time_bin is not None:
        with tempfile.NamedTemporaryFile(
            prefix="arks_time_", suffix=".txt", delete=False
        ) as tf:
            time_out = pathlib.Path(tf.name)
        try:
            wrapped = [time_bin, "-v", "-o", str(time_out), *cmd]
            t0 = time.perf_counter()
            res = subprocess.run(
                wrapped,
                cwd=str(cwd),
                env=env,
                input=stdin_bytes,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            wall_ms = (time.perf_counter() - t0) * 1000.0
            if res.returncode not in allowed_rcs:
                err = res.stderr.decode("utf-8", "replace")[:500]
                raise RuntimeError(
                    f"Command failed (rc={res.returncode}): {' '.join(cmd)}\nstderr: {err}"
                )
            rss_kb = parse_gnu_time_rss_kb(time_out)
            if rss_kb is not None:
                return wall_ms, rss_kb, "gnu_time_v", res.stdout
        finally:
            try:
                time_out.unlink()
            except OSError:
                pass

    # Fallback: per-child rusage via os.wait4 when available, else resource.getrusage.
    stdin_fh = None
    try:
        if stdin_bytes is not None:
            stdin_fh = tempfile.TemporaryFile()
            stdin_fh.write(stdin_bytes)
            stdin_fh.seek(0)

        t0 = time.perf_counter()
        proc = subprocess.Popen(
            cmd,
            cwd=str(cwd),
            env=env,
            stdin=stdin_fh if stdin_fh is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        out_chunks: list[bytes] = []
        err_chunks: list[bytes] = []
        assert proc.stdout is not None and proc.stderr is not None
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

        if hasattr(os, "wait4"):
            _, status, rusage = os.wait4(proc.pid, 0)
            wall_ms = (time.perf_counter() - t0) * 1000.0
            rc = os.waitstatus_to_exitcode(status)
            proc.returncode = rc
            raw_rss = int(rusage.ru_maxrss)
            rss_method = "wait4_rusage"
        else:
            rc = proc.wait()
            wall_ms = (time.perf_counter() - t0) * 1000.0
            raw_rss = int(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)
            rss_method = "getrusage_children"

        stdout = b"".join(out_chunks)
        stderr = b"".join(err_chunks)
        if rc not in allowed_rcs:
            err = stderr.decode("utf-8", "replace")[:500]
            raise RuntimeError(
                f"Command failed (rc={rc}): {' '.join(cmd)}\nstderr: {err}"
            )
        # macOS reports ru_maxrss in bytes; Linux reports KiB.
        rss_kb = raw_rss // 1024 if sys.platform == "darwin" else raw_rss
        return wall_ms, rss_kb, rss_method, stdout
    finally:
        if stdin_fh is not None:
            stdin_fh.close()


def measure_repeated(
    cmd: list[str],
    cwd: pathlib.Path,
    env: dict[str, str],
    repeats: int,
    time_bin: str | None,
    stdin_bytes: bytes | None = None,
) -> dict[str, Any]:
    samples_ms: list[float] = []
    peak_rss_kb = 0
    rss_method = "unknown"
    last_stdout = b""
    for _ in range(max(1, repeats)):
        ms, rss_kb, method, out = measure_once(
            cmd, cwd, env, time_bin=time_bin, stdin_bytes=stdin_bytes
        )
        samples_ms.append(ms)
        if rss_kb > peak_rss_kb:
            peak_rss_kb = rss_kb
        rss_method = method
        last_stdout = out
    sorted_ms = sorted(samples_ms)
    median_ms = sorted_ms[len(sorted_ms) // 2]
    return {
        "median_ms": round(median_ms, 2),
        "samples_ms": [round(x, 2) for x in samples_ms],
        "peak_rss_kb": peak_rss_kb,
        "rss_method": rss_method,
        "stdout": last_stdout,
    }


def total_pack_bytes(repo_dir: pathlib.Path) -> int:
    pack_dir = repo_dir / ".git" / "objects" / "pack"
    if not pack_dir.is_dir():
        pack_dir = repo_dir / "objects" / "pack"
    if not pack_dir.is_dir():
        return 0
    return sum(p.stat().st_size for p in pack_dir.glob("*.pack") if p.is_file())


def index_file_bytes(repo_dir: pathlib.Path) -> int:
    idx = repo_dir / ".git" / "index"
    if idx.is_file():
        return idx.stat().st_size
    return 0


def build_synthetic_monorepo(
    git_bin: str,
    repo_dir: pathlib.Path,
    env: dict[str, str],
    num_files: int,
    num_commits: int,
) -> tuple[str, str]:
    """Create a synthetic large monorepo via git fast-import.

    Returns (blame_target_relpath, sparse_cone_dir).
    """
    repo_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [git_bin, "init", "-q", "-b", "main"],
        cwd=str(repo_dir),
        env=env,
        check=True,
    )
    num_files = max(10, num_files)
    num_commits = max(2, num_commits)
    num_pkgs = max(10, min(250, max(10, num_files // 100)))
    blame_file = "hot_blame.txt"
    cone_dir = "pkg_000"

    proc = subprocess.Popen(
        [git_bin, "fast-import", "--quiet"],
        cwd=str(repo_dir),
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert proc.stdin is not None
    w = proc.stdin

    def write_inline(path: str, data: bytes) -> None:
        w.write(f"M 100644 inline {path}\ndata {len(data)}\n".encode("utf-8"))
        w.write(data)
        w.write(b"\n")

    base_ts = 1_700_000_000
    msg0 = b"initial monorepo snapshot\n"
    w.write(
        (
            f"commit refs/heads/main\n"
            f"mark :1\n"
            f"author Arks Bench <bench@example.com> {base_ts} +0000\n"
            f"committer Arks Bench <bench@example.com> {base_ts} +0000\n"
            f"data {len(msg0)}\n"
        ).encode("utf-8")
    )
    w.write(msg0)

    readme = (
        f"# Synthetic Large Monorepo\n"
        f"files={num_files} commits={num_commits} packages={num_pkgs}\n"
    ).encode("utf-8")
    write_inline("README.md", readme)

    blame_lines = [
        f"line {i:04d}: initial baseline token={i * 17 + 3}\n" for i in range(200)
    ]
    write_inline(blame_file, "".join(blame_lines).encode("utf-8"))

    for idx in range(num_files):
        pkg = idx % num_pkgs
        sub = "src" if (idx // num_pkgs) % 2 == 0 else "lib"
        rel = f"pkg_{pkg:03d}/{sub}/mod_{idx:06d}.txt"
        body = (
            f"package pkg_{pkg:03d} component {sub} id {idx}\n"
            f"checksum_seed={(idx * 2654435761) & 0xffffffff:08x}\n"
            f"payload: {'alpha beta gamma delta ' * 4}\n"
        ).encode("utf-8")
        write_inline(rel, body)

    # Generate deep commit history mutating both hot_blame.txt and scattered package files.
    for c in range(2, num_commits + 1):
        ts = base_ts + c * 60
        msg = f"commit {c:05d}: update package and hot_blame\n".encode("utf-8")
        w.write(
            (
                f"commit refs/heads/main\n"
                f"mark :{c}\n"
                f"author Arks Bench <bench@example.com> {ts} +0000\n"
                f"committer Arks Bench <bench@example.com> {ts} +0000\n"
                f"data {len(msg)}\n"
                f"{msg.decode('utf-8')}"
                f"from :{c - 1}\n"
            ).encode("utf-8")
        )
        line_idx = (c * 7) % len(blame_lines)
        blame_lines[line_idx] = (
            f"line {line_idx:04d}: revised in commit {c:05d} token={c * 31}\n"
        )
        write_inline(blame_file, "".join(blame_lines).encode("utf-8"))

        target_file_idx = (c * 13) % num_files
        pkg = target_file_idx % num_pkgs
        sub = "src" if (target_file_idx // num_pkgs) % 2 == 0 else "lib"
        rel = f"pkg_{pkg:03d}/{sub}/mod_{target_file_idx:06d}.txt"
        body = (
            f"package pkg_{pkg:03d} component {sub} id {target_file_idx}\n"
            f"revision={c}\n"
            f"payload: {'alpha beta gamma delta ' * 4}\n"
        ).encode("utf-8")
        write_inline(rel, body)

    w.write(b"done\n")
    w.close()
    proc.stdin = None
    _, err = proc.communicate()
    if proc.returncode != 0:
        raise RuntimeError(
            f"git fast-import failed (rc={proc.returncode}): "
            f"{err.decode('utf-8', 'replace')[:500]}"
        )

    subprocess.run(
        [git_bin, "checkout", "-q", "-f", "main"],
        cwd=str(repo_dir),
        env=env,
        check=True,
    )
    return blame_file, cone_dir


def resolve_repo_targets(
    git_bin: str,
    repo_dir: pathlib.Path,
    env: dict[str, str],
    explicit_blame: str | None,
    explicit_cone: str | None,
) -> tuple[str, str]:
    """Select representative blame file and sparse-checkout cone directory."""
    blame_file = explicit_blame
    if not blame_file:
        p = subprocess.run(
            [git_bin, "log", "-n", "50", "--no-merges", "--name-only", "--pretty=format:"],
            cwd=str(repo_dir),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        if p.returncode == 0:
            for line in p.stdout.splitlines():
                rel = line.strip()
                if not rel:
                    continue
                cand = repo_dir / rel
                if cand.is_file() and not cand.is_symlink():
                    try:
                        chunk = cand.read_bytes()[:4096]
                        if b"\x00" not in chunk:
                            blame_file = rel
                            break
                    except OSError:
                        continue
    ls_out = subprocess.run(
        [git_bin, "ls-files"],
        cwd=str(repo_dir),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=True,
    ).stdout
    tracked = [ln for ln in ls_out.splitlines() if ln]
    if not blame_file:
        for rel in tracked:
            cand = repo_dir / rel
            if cand.is_file() and not cand.is_symlink():
                blame_file = rel
                break
    if not blame_file:
        raise RuntimeError(f"Could not find a tracked regular file for blame in {repo_dir}")

    cone_dir = explicit_cone
    if not cone_dir:
        dir_counts: dict[str, int] = {}
        for rel in tracked:
            if "/" in rel:
                top = rel.split("/", 1)[0]
                dir_counts[top] = dir_counts.get(top, 0) + 1
        if dir_counts:
            # Pick a non-empty top-level directory with small file count for realistic cone speedup.
            cone_dir = min(dir_counts.items(), key=lambda kv: (kv[1], kv[0]))[0]
        else:
            cone_dir = ""
    return blame_file, cone_dir


def sample_packed_oids(
    git_bin: str, repo_dir: pathlib.Path, env: dict[str, str], limit: int = 500
) -> bytes:
    proc = subprocess.Popen(
        [git_bin, "rev-list", "--objects", "--all"],
        cwd=str(repo_dir),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert proc.stdout is not None
    oids: list[bytes] = []
    for raw_line in proc.stdout:
        parts = raw_line.strip().split(b" ", 1)
        if parts and parts[0]:
            oids.append(parts[0])
            if len(oids) >= limit:
                break
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
    if not oids:
        head = subprocess.run(
            [git_bin, "rev-parse", "HEAD"],
            cwd=str(repo_dir),
            env=env,
            stdout=subprocess.PIPE,
            check=True,
        ).stdout.strip()
        oids = [head]
    return b"\n".join(oids) + b"\n"


def clone_isolated(
    git_bin: str,
    src_repo: pathlib.Path,
    dst_repo: pathlib.Path,
    env: dict[str, str],
    no_hardlinks: bool,
) -> None:
    cmd = [git_bin, "clone", "--quiet", "--local"]
    if no_hardlinks:
        cmd.append("--no-hardlinks")
    cmd.extend([str(src_repo), str(dst_repo)])
    subprocess.run(cmd, env=env, check=True)


def ratio(a: float, b: float) -> float | None:
    if b <= 0.0:
        return None
    return round(a / b, 3)


def build_entry(
    name: str,
    arks_m: dict[str, Any],
    git_m: dict[str, Any],
    extra: dict[str, Any] | None = None,
) -> dict[str, Any]:
    entry: dict[str, Any] = {
        "workload": name,
        "arks_ms": arks_m["median_ms"],
        "git_ms": git_m["median_ms"],
        "ratio": ratio(arks_m["median_ms"], git_m["median_ms"]),
        "arks_rss_kb": arks_m["peak_rss_kb"],
        "git_rss_kb": git_m["peak_rss_kb"],
        "rss_ratio": ratio(float(arks_m["peak_rss_kb"]), float(git_m["peak_rss_kb"])),
        "rss_method": arks_m["rss_method"],
    }
    if extra:
        entry.update(extra)
    return entry


def format_table(results: list[dict[str, Any]]) -> str:
    header = (
        f"{'Workload':<38} {'arks(ms)':>10} {'git(ms)':>10} {'ratio':>8} "
        f"{'arks RSS(KB)':>13} {'git RSS(KB)':>12} {'notes'}"
    )
    sep = "-" * len(header)
    lines = [header, sep]
    for r in results:
        rat = f"{r['ratio']:.3f}x" if r["ratio"] is not None else "n/a"
        notes_parts: list[str] = []
        if "arks_pack_bytes" in r and "git_pack_bytes" in r:
            pr = r.get("pack_size_ratio")
            pr_s = f" ({pr:.3f}x)" if pr is not None else ""
            notes_parts.append(
                f"pack={r['arks_pack_bytes']}/{r['git_pack_bytes']}B{pr_s}"
            )
        if "arks_index_bytes" in r and "git_index_bytes" in r:
            notes_parts.append(
                f"idx={r['arks_index_bytes']}/{r['git_index_bytes']}B"
            )
        if "stdout_match" in r:
            notes_parts.append(
                "out=OK" if r["stdout_match"] else "out=DIFF"
            )
        lines.append(
            f"{r['workload']:<38} {r['arks_ms']:>10.2f} {r['git_ms']:>10.2f} {rat:>8} "
            f"{r['arks_rss_kb']:>13d} {r['git_rss_kb']:>12d} {' '.join(notes_parts)}"
        )
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Benchmark arks vs stock git on large real or synthetic repositories."
    )
    parser.add_argument(
        "--repo",
        type=pathlib.Path,
        default=None,
        help="Path to an existing large Git repository (never modified in place).",
    )
    parser.add_argument(
        "--synthetic-files",
        type=int,
        default=25000,
        help="File count when generating a synthetic monorepo (default: 25000).",
    )
    parser.add_argument(
        "--synthetic-commits",
        type=int,
        default=1000,
        help="Commit count when generating a synthetic monorepo (default: 1000).",
    )
    parser.add_argument(
        "--arks-bin",
        type=str,
        default=None,
        help="Path to arks binary (auto-detected if omitted).",
    )
    parser.add_argument(
        "--git-bin",
        type=str,
        default=shutil.which("git") or "git",
        help="Path to stock git binary (default: git on PATH).",
    )
    parser.add_argument(
        "--repeats",
        type=int,
        default=3,
        help="Number of repetitions per repeatable workload for median timing (default: 3).",
    )
    parser.add_argument(
        "--blame-file",
        type=str,
        default=None,
        help="Tracked file path for blame benchmark (auto-selected if omitted).",
    )
    parser.add_argument(
        "--sparse-cone",
        type=str,
        default=None,
        help="Top-level directory for sparse-checkout --cone --sparse-index (auto-selected if omitted).",
    )
    parser.add_argument(
        "--json-out",
        type=pathlib.Path,
        default=None,
        help="Optional path to write structured JSON benchmark results.",
    )
    args = parser.parse_args()

    arks_bin = args.arks_bin or detect_arks_binary()
    git_bin = args.git_bin
    repeats = max(1, args.repeats)
    env = make_env()
    time_bin = detect_time_binary()

    if not (os.path.isfile(arks_bin) and os.access(arks_bin, os.X_OK)):
        print(f"error: arks binary not executable: {arks_bin}", file=sys.stderr)
        return 2

    arks_ver = subprocess.run(
        [arks_bin, "--version"], env=env, stdout=subprocess.PIPE, text=True
    ).stdout.strip()
    git_ver = subprocess.run(
        [git_bin, "--version"], env=env, stdout=subprocess.PIPE, text=True
    ).stdout.strip()

    with tempfile.TemporaryDirectory(prefix="arks_large_bench_") as tmp_str:
        tmp = pathlib.Path(tmp_str)
        if args.repo is not None:
            repo_dir = args.repo.resolve()
            if not repo_dir.is_dir():
                print(f"error: --repo path does not exist: {repo_dir}", file=sys.stderr)
                return 2
            mode_info: dict[str, Any] = {
                "mode": "real_repo",
                "repo_path": str(repo_dir),
            }
            blame_file, cone_dir = resolve_repo_targets(
                git_bin, repo_dir, env, args.blame_file, args.sparse_cone
            )
        else:
            repo_dir = tmp / "synthetic_monorepo"
            t_build0 = time.perf_counter()
            blame_file, cone_dir = build_synthetic_monorepo(
                git_bin, repo_dir, env, args.synthetic_files, args.synthetic_commits
            )
            if args.blame_file:
                blame_file = args.blame_file
            if args.sparse_cone:
                cone_dir = args.sparse_cone
            build_ms = round((time.perf_counter() - t_build0) * 1000.0, 2)
            mode_info = {
                "mode": "synthetic",
                "synthetic_files": args.synthetic_files,
                "synthetic_commits": args.synthetic_commits,
                "fixture_build_ms": build_ms,
            }

        results: list[dict[str, Any]] = []

        # 1-5: Read-only workloads on the base repository.
        readonly_workloads: list[tuple[str, list[str]]] = [
            ("status", ["status", "--porcelain"]),
            ("log_-n_50_--oneline", ["log", "-n", "50", "--oneline"]),
            ("rev-list_--count_HEAD", ["rev-list", "--count", "HEAD"]),
            ("blame", ["blame", blame_file]),
            ("show_--stat_HEAD", ["show", "--stat", "HEAD"]),
        ]
        for name, subcmd in readonly_workloads:
            git_m = measure_repeated([git_bin, *subcmd], repo_dir, env, repeats, time_bin)
            arks_m = measure_repeated([arks_bin, *subcmd], repo_dir, env, repeats, time_bin)
            extra: dict[str, Any] = {}
            if name in ("status", "log_-n_50_--oneline", "rev-list_--count_HEAD"):
                extra["stdout_match"] = arks_m["stdout"] == git_m["stdout"]
            results.append(build_entry(name, arks_m, git_m, extra=extra))

        # 6: repack -ad in isolated non-hardlinked clones so both start identically.
        repack_git_ms: list[float] = []
        repack_arks_ms: list[float] = []
        repack_git_rss = 0
        repack_arks_rss = 0
        git_pack_bytes = 0
        arks_pack_bytes = 0
        repack_method = "unknown"
        for i in range(repeats):
            g_clone = tmp / f"repack_git_{i}"
            a_clone = tmp / f"repack_arks_{i}"
            clone_isolated(git_bin, repo_dir, g_clone, env, no_hardlinks=True)
            clone_isolated(git_bin, repo_dir, a_clone, env, no_hardlinks=True)
            gm, grss, method, _ = measure_once([git_bin, "repack", "-ad"], g_clone, env, time_bin)
            am, arss, method, _ = measure_once([arks_bin, "repack", "-ad"], a_clone, env, time_bin)
            repack_git_ms.append(gm)
            repack_arks_ms.append(am)
            repack_git_rss = max(repack_git_rss, grss)
            repack_arks_rss = max(repack_arks_rss, arss)
            repack_method = method
            git_pack_bytes = total_pack_bytes(g_clone)
            arks_pack_bytes = total_pack_bytes(a_clone)
            shutil.rmtree(g_clone, ignore_errors=True)
            shutil.rmtree(a_clone, ignore_errors=True)

        repack_git_ms.sort()
        repack_arks_ms.sort()
        results.append(
            build_entry(
                "repack_-ad",
                {
                    "median_ms": round(repack_arks_ms[len(repack_arks_ms) // 2], 2),
                    "peak_rss_kb": repack_arks_rss,
                    "rss_method": repack_method,
                },
                {
                    "median_ms": round(repack_git_ms[len(repack_git_ms) // 2], 2),
                    "peak_rss_kb": repack_git_rss,
                    "rss_method": repack_method,
                },
                extra={
                    "arks_pack_bytes": arks_pack_bytes,
                    "git_pack_bytes": git_pack_bytes,
                    "pack_size_ratio": ratio(float(arks_pack_bytes), float(git_pack_bytes)),
                },
            )
        )

        # 7: sparse-checkout set --cone --sparse-index <cone_dir> + status.
        sc_git_dir = tmp / "sparse_git"
        sc_arks_dir = tmp / "sparse_arks"
        clone_isolated(git_bin, repo_dir, sc_git_dir, env, no_hardlinks=False)
        clone_isolated(git_bin, repo_dir, sc_arks_dir, env, no_hardlinks=False)
        sc_args = ["sparse-checkout", "set", "--cone", "--sparse-index"]
        if cone_dir:
            sc_args.append(cone_dir)
        sc_git_m = measure_repeated([git_bin, *sc_args], sc_git_dir, env, 1, time_bin)
        sc_arks_m = measure_repeated([arks_bin, *sc_args], sc_arks_dir, env, 1, time_bin)
        results.append(
            build_entry(
                "sparse-checkout_--cone_--sparse-index",
                sc_arks_m,
                sc_git_m,
                extra={
                    "cone_dir": cone_dir,
                    "arks_index_bytes": index_file_bytes(sc_arks_dir),
                    "git_index_bytes": index_file_bytes(sc_git_dir),
                },
            )
        )
        sc_st_git = measure_repeated(
            [git_bin, "status", "--porcelain"], sc_git_dir, env, repeats, time_bin
        )
        sc_st_arks = measure_repeated(
            [arks_bin, "status", "--porcelain"], sc_arks_dir, env, repeats, time_bin
        )
        results.append(
            build_entry(
                "sparse-index_status",
                sc_st_arks,
                sc_st_git,
                extra={"stdout_match": sc_st_arks["stdout"] == sc_st_git["stdout"]},
            )
        )
        shutil.rmtree(sc_git_dir, ignore_errors=True)
        shutil.rmtree(sc_arks_dir, ignore_errors=True)

        # 8: multi-pack-index write + cat-file lookup.
        midx_git_dir = tmp / "midx_git"
        midx_arks_dir = tmp / "midx_arks"
        clone_isolated(git_bin, repo_dir, midx_git_dir, env, no_hardlinks=True)
        # Ensure packed objects exist and no stale multi-pack-index exists before measuring.
        subprocess.run(
            [git_bin, "repack", "-adq"], cwd=str(midx_git_dir), env=env, check=True
        )
        for p in (midx_git_dir / ".git" / "objects" / "pack").glob("multi-pack-index*"):
            p.unlink(missing_ok=True)
        shutil.copytree(midx_git_dir, midx_arks_dir, symlinks=True)

        midx_git_m = measure_repeated(
            [git_bin, "multi-pack-index", "write"], midx_git_dir, env, repeats, time_bin
        )
        midx_arks_m = measure_repeated(
            [arks_bin, "multi-pack-index", "write"], midx_arks_dir, env, repeats, time_bin
        )
        results.append(
            build_entry(
                "multi-pack-index_write",
                midx_arks_m,
                midx_git_m,
            )
        )

        oid_batch = sample_packed_oids(git_bin, midx_git_dir, env, limit=500)
        cf_git_m = measure_repeated(
            [git_bin, "cat-file", "--batch-check"],
            midx_git_dir,
            env,
            repeats,
            time_bin,
            stdin_bytes=oid_batch,
        )
        cf_arks_m = measure_repeated(
            [arks_bin, "cat-file", "--batch-check"],
            midx_arks_dir,
            env,
            repeats,
            time_bin,
            stdin_bytes=oid_batch,
        )
        results.append(
            build_entry(
                "cat-file_--batch-check_(midx_500)",
                cf_arks_m,
                cf_git_m,
                extra={"stdout_match": cf_arks_m["stdout"] == cf_git_m["stdout"]},
            )
        )

    valid_ratios = [r["ratio"] for r in results if r["ratio"] and r["ratio"] > 0]
    geomean_ratio = (
        round(math.exp(sum(math.log(x) for x in valid_ratios) / len(valid_ratios)), 3)
        if valid_ratios
        else None
    )

    payload: dict[str, Any] = {
        "schema": SCHEMA_VERSION,
        "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "arks_bin": arks_bin,
        "arks_version": arks_ver,
        "git_bin": git_bin,
        "git_version": git_ver,
        "repeats": repeats,
        "time_bin": time_bin,
        "blame_file": blame_file,
        "sparse_cone": cone_dir,
        "fixture": mode_info,
        "geomean_ratio": geomean_ratio,
        "workloads": results,
    }

    print(f"arks: {arks_ver}")
    print(f"git:  {git_ver}")
    print(f"mode: {mode_info['mode']} | blame={blame_file} | cone={cone_dir} | repeats={repeats}")
    print()
    print(format_table(results))
    if geomean_ratio is not None:
        print(f"\nGeomean wall-clock ratio (arks / git): {geomean_ratio:.3f}x")

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"Wrote JSON receipt: {args.json_out}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
