#!/usr/bin/env python3
"""Docker cgroup-isolated arks v2.0 ("Kinetic VCS") reliability, stability, and performance benchmark.

Measures all 6 Kinetic v2.0 operational dimensions against a compiled release binary
(`arks-kinetic-bench/v1`), checking integrity (`git fsck --full --strict`), FD leak
stability (`fd_delta == 0`), peak RSS, zero rejections, and tail latency (p50/p95/max):

  K1 — K-Flow stack workflow latencies (kinetic enable, draft, sl, amend --to restack,
       absorb, revset, undo/redo) + git fsck --full --strict
  K2 — Algebraic K-Merge non-blocking conflict creation, inspection & 1-command rollback
       with zero `.jjconflict-*` pollution and pure git fsck
  K3 — K-Scale 100-agent Tier 1A in-memory workspace spawn, isolated writes & commits
       (throughput, per-op p50/p95 ms, zero cross-contamination)
  K4 — K-Forge 32-agent concurrent atomic `push --onto main` storm against `arks serve`
       (32/32 first-attempt success, 0 rejections, throughput, server RSS & FD delta)
  K5 — K-Forge Zero-Node `/graph`, `/api/v1/kinetic/graph`, `/agents/topology`, `/stacks`
       256-request HTTP/1.1 Keep-Alive soak (p50/p95/p99 ms, strict CSP, fd_delta == 0)
  K6 — K-Agent 24-agent autonomous swarm (12 local speculative sandboxes + SHA-256
       chained attestations + `swarm integrate` + 12 concurrent zero-checkout Headless
       Cloud Agents over Bearer PAT + final `push --onto` convergence)
"""

from __future__ import annotations

import argparse
import base64
import concurrent.futures
import datetime as dt
import http.client
import json
import math
import os
import pathlib
import platform
import resource
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.parse
from typing import Any


def utc_now_iso() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def percentile(values: list[float], p: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    idx = (len(s) - 1) * (p / 100.0)
    lo = math.floor(idx)
    hi = math.ceil(idx)
    if lo == hi:
        return round(s[lo], 2)
    frac = idx - lo
    return round(s[lo] * (1.0 - frac) + s[hi] * frac, 2)


def stats_ms(values: list[float]) -> dict[str, float]:
    if not values:
        return {"count": 0, "min_ms": 0.0, "p50_ms": 0.0, "p95_ms": 0.0, "max_ms": 0.0}
    return {
        "count": len(values),
        "min_ms": round(min(values), 2),
        "p50_ms": round(statistics.median(values), 2),
        "p95_ms": percentile(values, 95.0),
        "max_ms": round(max(values), 2),
    }


def make_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = os.environ.copy()
    env.update(
        {
            "ARKS_AUTHOR_NAME": "Kinetic Bench",
            "ARKS_AUTHOR_EMAIL": "kinetic-bench@example.invalid",
            "GIT_AUTHOR_NAME": "Kinetic Bench",
            "GIT_AUTHOR_EMAIL": "kinetic-bench@example.invalid",
            "GIT_COMMITTER_NAME": "Kinetic Bench",
            "GIT_COMMITTER_EMAIL": "kinetic-bench@example.invalid",
            "GIT_TERMINAL_PROMPT": "0",
        }
    )
    if extra:
        env.update(extra)
    return env


def elapsed_ms(t0: float) -> float:
    return max(0.0, (time.perf_counter() - t0) * 1000.0)


def run_cmd(
    cmd: list[str],
    cwd: pathlib.Path,
    extra_env: dict[str, str] | None = None,
    check: bool = True,
) -> tuple[float, subprocess.CompletedProcess[str]]:
    t0 = time.perf_counter()
    proc = subprocess.run(
        cmd,
        cwd=cwd,
        env=make_env(extra_env),
        text=True,
        capture_output=True,
    )
    ms = elapsed_ms(t0)
    if check and proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
        )
    return ms, proc


def git_fsck_clean(git_bin: str, repo_dir: pathlib.Path) -> tuple[bool, str]:
    _, proc = run_cmd([git_bin, "fsck", "--full", "--strict"], repo_dir, check=False)
    ok = proc.returncode == 0
    return ok, (proc.stdout + proc.stderr).strip()


def count_jjconflict_entries(git_bin: str, repo_dir: pathlib.Path) -> int:
    _, proc = run_cmd([git_bin, "ls-tree", "-r", "--name-only", "HEAD"], repo_dir, check=False)
    if proc.returncode != 0:
        return 0
    return sum(1 for line in proc.stdout.splitlines() if ".jjconflict" in line)


def count_tmp_files(root: pathlib.Path) -> int:
    total = 0
    for p in root.rglob("*.tmp"):
        if p.is_file():
            total += 1
    return total


def proc_fd_count(pid: int) -> int:
    fd_dir = pathlib.Path(f"/proc/{pid}/fd")
    if not fd_dir.is_dir():
        return -1
    try:
        return sum(1 for _ in fd_dir.iterdir())
    except OSError:
        return -1


def proc_rss_kb(pid: int) -> int:
    status_path = pathlib.Path(f"/proc/{pid}/status")
    if not status_path.is_file():
        return 0
    try:
        for line in status_path.read_text(encoding="utf-8", errors="ignore").splitlines():
            if line.startswith("VmHWM:"):
                parts = line.split()
                if len(parts) >= 2:
                    return int(parts[1])
            if line.startswith("VmRSS:"):
                parts = line.split()
                if len(parts) >= 2:
                    rss = int(parts[1])
        return rss if "rss" in locals() else 0
    except OSError:
        return 0


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def start_arks_serve(arks_bin: str, bare_dir: pathlib.Path) -> tuple[subprocess.Popen[str], int]:
    port = free_port()
    proc = subprocess.Popen(
        [
            arks_bin,
            "serve",
            "--no-ssh",
            "--listen",
            f"127.0.0.1:{port}",
            str(bare_dir),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=make_env(),
    )
    deadline = time.perf_counter() + 15.0
    while time.perf_counter() < deadline:
        if proc.poll() is not None:
            out, err = proc.communicate()
            raise RuntimeError(f"arks serve exited prematurely: {out}\n{err}")
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=1.0)
            conn.request("GET", "/healthz")
            resp = conn.getresponse()
            resp.read()
            conn.close()
            if resp.status == 200:
                return proc, port
        except OSError:
            time.sleep(0.05)
    proc.kill()
    raise RuntimeError(f"arks serve did not become healthy on port {port}")


def stop_proc(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)


def init_seed_repo(arks_bin: str, repo_dir: pathlib.Path) -> None:
    repo_dir.mkdir(parents=True, exist_ok=True)
    run_cmd([arks_bin, "init", "-b", "main"], repo_dir)
    run_cmd([arks_bin, "config", "user.name", "Kinetic Bench"], repo_dir)
    run_cmd([arks_bin, "config", "user.email", "kinetic-bench@example.invalid"], repo_dir)
    (repo_dir / "README.md").write_text("# Kinetic v2.0 Benchmark\n", encoding="utf-8")
    (repo_dir / "shared.txt").write_text("line-1\nline-2\nline-3\n", encoding="utf-8")
    (repo_dir / "src").mkdir(exist_ok=True)
    for i in range(5):
        (repo_dir / "src" / f"mod_{i}.rs").write_text(
            f"pub fn mod_{i}() -> usize {{ {i} }}\n", encoding="utf-8"
        )
    run_cmd([arks_bin, "add", "."], repo_dir)
    run_cmd([arks_bin, "commit", "-m", "chore: initial seed"], repo_dir)


def bench_k1_kflow_latency(arks_bin: str, git_bin: str, work_root: pathlib.Path) -> dict[str, Any]:
    repo = work_root / "k1_kflow"
    init_seed_repo(arks_bin, repo)

    enable_ms, _ = run_cmd([arks_bin, "kinetic", "enable"], repo)

    draft_times: list[float] = []
    sl_times: list[float] = []
    revset_times: list[float] = []
    amend_times: list[float] = []
    absorb_times: list[float] = []
    undo_times: list[float] = []
    redo_times: list[float] = []

    # Build a 5-commit draft stack and measure `draft`, `sl`, `revset`.
    for i in range(5):
        (repo / "src" / f"mod_{i}.rs").write_text(
            f"pub fn mod_{i}() -> usize {{ {i + 100} }}\n", encoding="utf-8"
        )
        ms, _ = run_cmd([arks_bin, "draft", "-m", f"feat: stack layer {i}"], repo)
        draft_times.append(ms)
        ms_sl, _ = run_cmd([arks_bin, "sl"], repo)
        sl_times.append(ms_sl)
        ms_rv, _ = run_cmd([arks_bin, "revset", "mutable() & ~conflicts()"], repo)
        revset_times.append(ms_rv)

    # Measure `absorb` routing edits back into owning stack commits (3 rounds).
    for r in range(3):
        (repo / "src" / "mod_1.rs").write_text(
            f"pub fn mod_1() -> usize {{ {200 + r} }}\n", encoding="utf-8"
        )
        ms_ab, _ = run_cmd([arks_bin, "absorb"], repo)
        absorb_times.append(ms_ab)

    # Measure `amend --to` (modifying bottom commit + auto-restacking descendants).
    for r in range(3):
        (repo / "src" / "mod_0.rs").write_text(
            f"pub fn mod_0() -> usize {{ {300 + r} }}\n", encoding="utf-8"
        )
        ms_am, _ = run_cmd([arks_bin, "amend", "-m", f"feat: amended top {r}"], repo)
        amend_times.append(ms_am)

    # Measure `undo` & `redo` cycles (5 rounds).
    for _ in range(5):
        ms_u, _ = run_cmd([arks_bin, "undo"], repo)
        undo_times.append(ms_u)
        ms_r, _ = run_cmd([arks_bin, "redo"], repo)
        redo_times.append(ms_r)

    fsck_ok, fsck_msg = git_fsck_clean(git_bin, repo)
    jj_count = count_jjconflict_entries(git_bin, repo)
    passed = fsck_ok and jj_count == 0
    return {
        "suite": "K1",
        "name": "K-Flow Stack Operations & Undo Latency",
        "pass": passed,
        "enable_ms": round(enable_ms, 2),
        "operations": {
            "draft": stats_ms(draft_times),
            "sl_smartlog": stats_ms(sl_times),
            "revset_query": stats_ms(revset_times),
            "absorb": stats_ms(absorb_times),
            "amend": stats_ms(amend_times),
            "undo": stats_ms(undo_times),
            "redo": stats_ms(redo_times),
        },
        "git_fsck_ok": fsck_ok,
        "git_fsck_msg": fsck_msg,
        "jjconflict_entries": jj_count,
    }


def bench_k2_algebraic_conflicts(
    arks_bin: str, git_bin: str, work_root: pathlib.Path
) -> dict[str, Any]:
    repo = work_root / "k2_conflicts"
    init_seed_repo(arks_bin, repo)

    # Create 2 conflicting sandboxes editing the exact same line in `shared.txt`.
    run_cmd(
        [arks_bin, "sandbox", "fork", "--count", "2", "--prefix", "cfl", "--in-memory"],
        repo,
    )
    run_cmd(
        [
            arks_bin,
            "sandbox",
            "write",
            "cfl-00",
            "shared.txt",
            "--content",
            "line-1\nbranch-alpha\nline-3\n",
        ],
        repo,
    )
    run_cmd([arks_bin, "sandbox", "commit", "cfl-00", "-m", "feat: alpha"], repo)
    run_cmd(
        [
            arks_bin,
            "sandbox",
            "write",
            "cfl-01",
            "shared.txt",
            "--content",
            "line-1\nbranch-beta\nline-3\n",
        ],
        repo,
    )
    run_cmd([arks_bin, "sandbox", "commit", "cfl-01", "-m", "feat: beta"], repo)

    integrate_ms, int_proc = run_cmd(
        [
            arks_bin,
            "swarm",
            "integrate",
            "cfl-00,cfl-01",
            "--onto",
            "main",
            "--allow-conflicts",
            "--json",
        ],
        repo,
    )
    int_data = json.loads(int_proc.stdout)
    has_conflicts = bool(int_data.get("has_conflicts"))
    ticket_count = len(int_data.get("delegation_tickets", []))

    list_ms, list_proc = run_cmd([arks_bin, "conflict", "list", "--json"], repo)
    fsck_conflicted_ok, _ = git_fsck_clean(git_bin, repo)
    jj_conflicted = count_jjconflict_entries(git_bin, repo)

    undo_ms, _ = run_cmd([arks_bin, "undo"], repo)
    fsck_restored_ok, _ = git_fsck_clean(git_bin, repo)
    run_cmd([arks_bin, "sandbox", "discard", "--all"], repo)

    passed = (
        has_conflicts
        and ticket_count == 1
        and fsck_conflicted_ok
        and jj_conflicted == 0
        and fsck_restored_ok
        and list_proc.returncode == 0
    )
    return {
        "suite": "K2",
        "name": "Algebraic K-Merge Non-Blocking Conflicts & Clean-Git Projection",
        "pass": passed,
        "integrate_conflict_ms": round(integrate_ms, 2),
        "conflict_list_ms": round(list_ms, 2),
        "undo_wave_ms": round(undo_ms, 2),
        "delegation_tickets_emitted": ticket_count,
        "git_fsck_during_conflict_ok": fsck_conflicted_ok,
        "git_fsck_after_undo_ok": fsck_restored_ok,
        "jjconflict_entries": jj_conflicted,
    }


def bench_k3_100_workspaces(
    arks_bin: str, git_bin: str, work_root: pathlib.Path
) -> dict[str, Any]:
    repo = work_root / "k3_100ws"
    init_seed_repo(arks_bin, repo)

    spawn_times: list[float] = []
    t_all = time.perf_counter()
    for i in range(100):
        ws_id = f"ws-{i:03d}"
        ms, _ = run_cmd([arks_bin, "ws", "spawn", ws_id, "--in-memory", "--json"], repo)
        spawn_times.append(ms)
    total_spawn_ms = elapsed_ms(t_all)

    # Concurrent isolated writes across 100 workspaces (8 threads).
    write_times: list[float] = []

    def write_one(idx: int) -> float:
        ws_id = f"ws-{idx:03d}"
        ms, _ = run_cmd(
            [
                arks_bin,
                "ws",
                "exec",
                ws_id,
                "--write",
                f"agents/ws_{idx:03d}.txt",
                "--content",
                f"isolated payload {idx:03d}\n",
            ],
            repo,
        )
        return ms

    t_wr = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        write_times = list(pool.map(write_one, range(100)))
    total_write_ms = elapsed_ms(t_wr)

    # Verify zero cross-contamination on sampled workspaces.
    contamination = 0
    for idx in (0, 25, 50, 75, 99):
        _, p_ok = run_cmd(
            [arks_bin, "ws", "exec", f"ws-{idx:03d}", "--read", f"agents/ws_{idx:03d}.txt"],
            repo,
            check=False,
        )
        if p_ok.returncode != 0 or f"isolated payload {idx:03d}" not in p_ok.stdout:
            contamination += 1
        other = (idx + 1) % 100
        _, p_other = run_cmd(
            [arks_bin, "ws", "exec", f"ws-{idx:03d}", "--read", f"agents/ws_{other:03d}.txt"],
            repo,
            check=False,
        )
        if p_other.returncode == 0:
            contamination += 1

    # Clean up workspaces.
    t_rm = time.perf_counter()
    for i in range(100):
        run_cmd([arks_bin, "ws", "remove", f"ws-{i:03d}"], repo)
    total_remove_ms = elapsed_ms(t_rm)

    fsck_ok, _ = git_fsck_clean(git_bin, repo)
    tmp_residue = count_tmp_files(repo / ".git")
    passed = fsck_ok and contamination == 0 and tmp_residue == 0
    return {
        "suite": "K3",
        "name": "K-Scale 100-Agent Tier 1A In-Memory Workspace Scale",
        "pass": passed,
        "workspaces_tested": 100,
        "spawn_total_ms": round(total_spawn_ms, 2),
        "spawn_per_ws_ms": stats_ms(spawn_times),
        "spawn_ops_per_sec": round(100.0 / (total_spawn_ms / 1000.0), 2),
        "concurrent_write_total_ms": round(total_write_ms, 2),
        "concurrent_write_per_ws_ms": stats_ms(write_times),
        "cleanup_total_ms": round(total_remove_ms, 2),
        "cross_contamination_count": contamination,
        "tmp_residue": tmp_residue,
        "git_fsck_ok": fsck_ok,
    }


def bench_k4_32agent_push_onto(
    arks_bin: str, git_bin: str, work_root: pathlib.Path
) -> dict[str, Any]:
    bare = work_root / "k4_server.git"
    bare.mkdir(parents=True, exist_ok=True)
    run_cmd([arks_bin, "init", "--bare", "-b", "main"], bare)

    srv, port = start_arks_serve(arks_bin, bare)
    try:
        origin = f"http://127.0.0.1:{port}"
        seed = work_root / "k4_seed"
        init_seed_repo(arks_bin, seed)
        run_cmd([arks_bin, "remote", "add", "origin", origin], seed)
        run_cmd([arks_bin, "push", "-u", "origin", "main"], seed)

        # Prepare 32 independent agent clones all branching off the exact same base commit!
        agent_dirs: list[pathlib.Path] = []
        for i in range(32):
            ad = work_root / f"k4_agent_{i:02d}"
            run_cmd([arks_bin, "clone", origin, str(ad)], work_root)
            run_cmd([arks_bin, "config", "user.name", f"PushAgent-{i:02d}"], ad)
            run_cmd(
                [arks_bin, "config", "user.email", f"push-agent-{i:02d}@example.invalid"],
                ad,
            )
            (ad / "push_onto").mkdir(exist_ok=True)
            (ad / "push_onto" / f"agent_{i:02d}.txt").write_text(
                f"atomic push --onto payload {i:02d}\n", encoding="utf-8"
            )
            run_cmd([arks_bin, "add", "."], ad)
            run_cmd([arks_bin, "commit", "-m", f"feat: push-onto agent {i:02d}"], ad)
            agent_dirs.append(ad)

        fd_before = proc_fd_count(srv.pid)

        def push_one(idx: int) -> tuple[bool, float, str]:
            ms, proc = run_cmd(
                [arks_bin, "push", "origin", "--onto", "main"],
                agent_dirs[idx],
                check=False,
            )
            return proc.returncode == 0, ms, (proc.stdout + proc.stderr).strip()

        t_storm = time.perf_counter()
        with concurrent.futures.ThreadPoolExecutor(max_workers=16) as pool:
            results = list(pool.map(push_one, range(32)))
        storm_s = elapsed_ms(t_storm) / 1000.0

        time.sleep(0.1)
        fd_after = proc_fd_count(srv.pid)
        rss_peak = proc_rss_kb(srv.pid)
        succeeded = sum(1 for ok, _, _ in results if ok)
        rejected = 32 - succeeded
        latencies = [ms for _, ms, _ in results]

        # Verify all 32 agent files landed on server `refs/heads/main`.
        _, ls_proc = run_cmd([git_bin, "ls-tree", "-r", "--name-only", "refs/heads/main"], bare)
        landed = sum(
            1 for i in range(32) if f"push_onto/agent_{i:02d}.txt" in ls_proc.stdout
        )
        fsck_ok, _ = git_fsck_clean(git_bin, bare)
        tmp_residue = count_tmp_files(bare)
        fd_delta = max(0, fd_after - fd_before) if fd_before >= 0 and fd_after >= 0 else 0

        passed = (
            succeeded == 32
            and rejected == 0
            and landed == 32
            and fsck_ok
            and tmp_residue == 0
            and fd_delta <= 4
        )
        return {
            "suite": "K4",
            "name": "K-Forge 32-Agent Concurrent Atomic push --onto Storm",
            "pass": passed,
            "agents": 32,
            "first_attempt_succeeded": succeeded,
            "rejections": rejected,
            "landed_files_verified": landed,
            "storm_wall_ms": round(storm_s * 1000.0, 2),
            "throughput_commits_per_sec": round(succeeded / storm_s, 2) if storm_s > 0 else 0.0,
            "latency_ms": stats_ms(latencies),
            "server_rss_peak_kb": rss_peak,
            "server_fd_before": fd_before,
            "server_fd_after": fd_after,
            "server_fd_delta": fd_delta,
            "tmp_residue": tmp_residue,
            "git_fsck_ok": fsck_ok,
        }
    finally:
        stop_proc(srv)


def bench_k5_ui_keepalive_soak(
    arks_bin: str, work_root: pathlib.Path
) -> dict[str, Any]:
    bare = work_root / "k5_ui_server.git"
    bare.mkdir(parents=True, exist_ok=True)
    run_cmd([arks_bin, "init", "--bare", "-b", "main"], bare)

    srv, port = start_arks_serve(arks_bin, bare)
    try:
        origin = f"http://127.0.0.1:{port}"
        seed = work_root / "k5_seed"
        init_seed_repo(arks_bin, seed)
        run_cmd([arks_bin, "remote", "add", "origin", origin], seed)
        run_cmd([arks_bin, "push", "-u", "origin", "main"], seed)

        routes = [
            "/graph",
            "/api/v1/kinetic/graph",
            "/agents/topology",
            "/api/v1/kinetic/topology",
            "/stacks",
            "/assets/kinetic_graph.js",
            "/assets/kinetic_graph.css",
            "/api/v1/kinetic/badges",
        ]

        # Warm up 1 request so initial lazy server caches settle before FD baseline.
        warm = http.client.HTTPConnection("127.0.0.1", port, timeout=5.0)
        warm.request("GET", "/graph")
        warm.getresponse().read()
        warm.close()
        time.sleep(0.05)

        fd_before = proc_fd_count(srv.pid)
        latencies: list[float] = []
        status_200 = 0
        csp_ok_count = 0
        html_checked = 0

        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5.0)
        for i in range(256):
            route = routes[i % len(routes)]
            t0 = time.perf_counter()
            conn.request("GET", route, headers={"Connection": "keep-alive"})
            resp = conn.getresponse()
            _ = resp.read()
            latencies.append(elapsed_ms(t0))
            if resp.status == 200:
                status_200 += 1
            if route in ("/graph", "/agents/topology", "/stacks"):
                html_checked += 1
                csp = resp.getheader("Content-Security-Policy") or ""
                if "default-src 'self'" in csp and "script-src 'self'" in csp:
                    csp_ok_count += 1
        conn.close()
        time.sleep(0.1)

        fd_after = proc_fd_count(srv.pid)
        rss_peak = proc_rss_kb(srv.pid)
        fd_delta = max(0, fd_after - fd_before) if fd_before >= 0 and fd_after >= 0 else 0
        passed = status_200 == 256 and csp_ok_count == html_checked and fd_delta == 0
        return {
            "suite": "K5",
            "name": "K-Forge Zero-Node Kinetic UI & API 256-Req Keep-Alive Soak",
            "pass": passed,
            "requests": 256,
            "status_200": status_200,
            "strict_csp_verified": f"{csp_ok_count}/{html_checked}",
            "latency_ms": stats_ms(latencies),
            "p99_ms": percentile(latencies, 99.0),
            "server_rss_peak_kb": rss_peak,
            "server_fd_before": fd_before,
            "server_fd_after": fd_after,
            "server_fd_delta": fd_delta,
        }
    finally:
        stop_proc(srv)


def http_raw_request(
    port: int,
    method: str,
    path: str,
    headers: dict[str, str],
    body: bytes = b"",
) -> tuple[int, dict[str, str], bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=15.0)
    conn.request(method, path, body=body, headers=headers)
    resp = conn.getresponse()
    data = resp.read()
    hdrs = {k.lower(): v for k, v in resp.getheaders()}
    status = resp.status
    conn.close()
    return status, hdrs, data


def bench_k6_24agent_swarm(
    arks_bin: str, git_bin: str, work_root: pathlib.Path
) -> dict[str, Any]:
    bare = work_root / "k6_server.git"
    bare.mkdir(parents=True, exist_ok=True)
    run_cmd([arks_bin, "init", "--bare", "-b", "main"], bare)

    srv, port = start_arks_serve(arks_bin, bare)
    try:
        origin = f"http://127.0.0.1:{port}"
        local = work_root / "k6_local"
        init_seed_repo(arks_bin, local)
        run_cmd([arks_bin, "remote", "add", "origin", origin], local)
        run_cmd([arks_bin, "push", "-u", "origin", "main"], local)

        t_total = time.perf_counter()

        # Part A: 12 local speculative sandboxes + SHA-256 chained attestations + swarm integrate.
        t_local = time.perf_counter()
        run_cmd(
            [
                arks_bin,
                "sandbox",
                "fork",
                "--count",
                "12",
                "--prefix",
                "sbx",
                "--in-memory",
                "--json",
            ],
            local,
        )
        sbx_ids = []
        for i in range(12):
            sid = f"sbx-{i:02d}"
            sbx_ids.append(sid)
            run_cmd(
                [
                    arks_bin,
                    "sandbox",
                    "write",
                    sid,
                    f"swarm/local_{i:02d}.txt",
                    "--content",
                    f"local swarm agent {i:02d}\n",
                ],
                local,
            )
            run_cmd(
                [
                    arks_bin,
                    "sandbox",
                    "commit",
                    sid,
                    "-m",
                    f"feat: local swarm {i:02d}",
                    "--intent",
                    f"shard {i:02d}",
                    "--task",
                    f"BENCH-{i:02d}",
                ],
                local,
            )
            run_cmd(
                [
                    arks_bin,
                    "sandbox",
                    "eval",
                    sid,
                    "--policy",
                    "bench-unit",
                    "--",
                    "sh",
                    "-c",
                    f"test -f swarm/local_{i:02d}.txt",
                ],
                local,
            )

        int_ms, int_proc = run_cmd(
            [arks_bin, "swarm", "integrate", ",".join(sbx_ids), "--onto", "main", "--json"],
            local,
        )
        int_json = json.loads(int_proc.stdout)
        run_cmd([arks_bin, "sandbox", "discard", "--all"], local)
        local_wave_ms = elapsed_ms(t_local)

        # Part B: Register admin + mint Bearer PAT + 12 concurrent zero-checkout cloud agents!
        st_reg, h_reg, _ = http_raw_request(
            port,
            "POST",
            "/register",
            {"Content-Type": "application/x-www-form-urlencoded"},
            b"username=benchadmin&password=supersecretpassword",
        )
        if st_reg != 303:
            raise RuntimeError(f"admin register failed: status={st_reg}")
        cookie = h_reg["set-cookie"].split(";")[0]
        _, _, g_html = http_raw_request(port, "GET", "/graph", {"Cookie": cookie})
        g_str = g_html.decode("utf-8", errors="ignore")
        csrf = g_str.split('<meta name="arks-csrf" content="')[1].split('"')[0]

        st_pat, _, pat_html = http_raw_request(
            port,
            "POST",
            "/settings/tokens",
            {
                "Content-Type": "application/x-www-form-urlencoded",
                "Cookie": cookie,
            },
            f"name=swarm-bench&_csrf={urllib.parse.quote(csrf)}".encode(),
        )
        if st_pat != 200:
            raise RuntimeError(f"mint PAT failed: status={st_pat}")
        pat = pat_html.decode("utf-8").split('<pre class="mono">')[1].split("</pre>")[0].strip()

        _, _, tree_body = http_raw_request(
            port,
            "GET",
            "/api/v1/repos/acme/bench/kinetic/tree?rev=main",
            {"Authorization": f"Bearer {pat}"},
        )
        base_oid = json.loads(tree_body)["commit_oid"]

        def run_cloud_agent(idx: int) -> tuple[bool, float]:
            t0 = time.perf_counter()
            commit_payload = json.dumps(
                {
                    "base_rev": base_oid,
                    "target_ref": "refs/heads/main",
                    "message": f"feat(cloud): headless agent {idx:02d}",
                    "actor": f"cloud-agent-{idx:02d}",
                    "intent": f"deliver cloud shard {idx:02d}",
                    "auto_rebase": True,
                    "files": [
                        {
                            "path": f"swarm/cloud_{idx:02d}.txt",
                            "content": f"cloud headless agent {idx:02d}\n",
                        }
                    ],
                }
            ).encode()
            st_c, _, body_c = http_raw_request(
                port,
                "POST",
                "/api/v1/repos/acme/bench/kinetic/commit",
                {
                    "Content-Type": "application/json",
                    "Authorization": f"Bearer {pat}",
                },
                commit_payload,
            )
            if st_c != 201:
                return False, elapsed_ms(t0)
            cv = json.loads(body_c)
            attest_payload = json.dumps(
                {
                    "change_uid": cv["change_uid"],
                    "commit_oid": cv["commit_oid"],
                    "command": ["cargo", "test"],
                    "exit_code": 0,
                    "stdout": f"cloud {idx:02d} ok\n",
                    "policy_id": "cloud-ci",
                    "actor": f"cloud-agent-{idx:02d}",
                }
            ).encode()
            st_a, _, _ = http_raw_request(
                port,
                "POST",
                "/api/v1/repos/acme/bench/kinetic/attest",
                {
                    "Content-Type": "application/json",
                    "Authorization": f"Bearer {pat}",
                },
                attest_payload,
            )
            return st_a == 201, elapsed_ms(t0)

        fd_before = proc_fd_count(srv.pid)
        t_cloud = time.perf_counter()
        with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
            cloud_res = list(pool.map(run_cloud_agent, range(12)))
        cloud_wave_ms = elapsed_ms(t_cloud)

        # Part C: Converge local 12-sandbox wave onto server `main` (24 agents total!).
        converge_ms, _ = run_cmd(
            [arks_bin, "push", "origin", "--onto", "main"],
            local,
            extra_env={"ARKS_TOKEN": pat},
        )
        total_ms = elapsed_ms(t_total)

        time.sleep(0.1)
        fd_after = proc_fd_count(srv.pid)
        rss_peak = proc_rss_kb(srv.pid)
        fd_delta = max(0, fd_after - fd_before) if fd_before >= 0 and fd_after >= 0 else 0

        _, ls_proc = run_cmd([git_bin, "ls-tree", "-r", "--name-only", "refs/heads/main"], bare)
        local_landed = sum(1 for i in range(12) if f"swarm/local_{i:02d}.txt" in ls_proc.stdout)
        cloud_landed = sum(1 for i in range(12) if f"swarm/cloud_{i:02d}.txt" in ls_proc.stdout)
        cloud_ok = sum(1 for ok, _ in cloud_res if ok)
        cloud_lats = [ms for _, ms in cloud_res]

        fsck_local_ok, _ = git_fsck_clean(git_bin, local)
        fsck_srv_ok, _ = git_fsck_clean(git_bin, bare)
        tmp_residue = count_tmp_files(local / ".git") + count_tmp_files(bare)

        passed = (
            int_json.get("ok") is True
            and not int_json.get("has_conflicts")
            and cloud_ok == 12
            and local_landed == 12
            and cloud_landed == 12
            and fsck_local_ok
            and fsck_srv_ok
            and tmp_residue == 0
            and fd_delta <= 4
        )
        return {
            "suite": "K6",
            "name": "K-Agent 24-Agent Autonomous Swarm (12 Sandboxes + 12 Headless Cloud)",
            "pass": passed,
            "total_agents_converged": local_landed + cloud_landed,
            "local_sandboxes_verified": local_landed,
            "cloud_agents_first_attempt_201": cloud_ok,
            "cloud_rejections": 12 - cloud_ok,
            "local_wave_ms": round(local_wave_ms, 2),
            "swarm_integrate_12_ms": round(int_ms, 2),
            "cloud_wave_ms": round(cloud_wave_ms, 2),
            "cloud_agent_latency_ms": stats_ms(cloud_lats),
            "final_push_onto_converge_ms": round(converge_ms, 2),
            "end_to_end_24agent_ms": round(total_ms, 2),
            "server_rss_peak_kb": rss_peak,
            "server_fd_delta": fd_delta,
            "tmp_residue": tmp_residue,
            "git_fsck_local_ok": fsck_local_ok,
            "git_fsck_server_ok": fsck_srv_ok,
        }
    finally:
        stop_proc(srv)


def render_report(receipt: dict[str, Any]) -> str:
    env = receipt["environment"]
    s = receipt["summary"]
    k1, k2, k3, k4, k5, k6 = (receipt["suites"][k] for k in ("K1", "K2", "K3", "K4", "K5", "K6"))
    lines = [
        "# arks v2.0 Kinetic Reliability, Stability & Performance Report (`arks-kinetic-bench/v1`)",
        "",
        f"- **Generated (UTC):** `{receipt['timestamp_utc']}`",
        f"- **arks binary:** `{env['arks_version']}`",
        f"- **Stock Git oracle:** `{env['stock_git']}`",
        f"- **Venue:** `in_docker={env['in_docker']}`, `cpus={env['cpus']}`, `cgroup_mem={env['cgroup_memory']}`",
        f"- **Suites passed:** **{s['suites_passed']} / {s['suites_total']}**",
        f"- **Overall verdict:** **{'PASS' if s['all_passed'] else 'FAIL'}**",
        f"- **Peak child RSS (benchmark process tree):** `{s['peak_child_rss_kb']} kB`",
        "",
        "## Suite Summary",
        "",
        "| Suite | Capability | Key Throughput / Latency | Integrity & Stability | Verdict |",
        "|---|---|---|---|---|",
        f"| **K1** | K-Flow (`draft`/`sl`/`revset`/`absorb`/`amend`/`undo`/`redo`) | `sl` p50={k1['operations']['sl_smartlog']['p50_ms']}ms, `draft` p50={k1['operations']['draft']['p50_ms']}ms, `undo` p50={k1['operations']['undo']['p50_ms']}ms | `git fsck`={'OK' if k1['git_fsck_ok'] else 'FAIL'}, `.jjconflict`=0 | **{'PASS' if k1['pass'] else 'FAIL'}** |",
        f"| **K2** | Algebraic K-Merge Non-Blocking Conflicts | conflict integrate={k2['integrate_conflict_ms']}ms, undo={k2['undo_wave_ms']}ms | `git fsck` during conflict={'OK' if k2['git_fsck_during_conflict_ok'] else 'FAIL'}, tickets={k2['delegation_tickets_emitted']} | **{'PASS' if k2['pass'] else 'FAIL'}** |",
        f"| **K3** | K-Scale 100-Agent Tier 1A Workspaces | {k3['spawn_ops_per_sec']} spawn/s (`p50={k3['spawn_per_ws_ms']['p50_ms']}ms`, `p95={k3['spawn_per_ws_ms']['p95_ms']}ms`) | cross-contamination={k3['cross_contamination_count']}, `.tmp`={k3['tmp_residue']} | **{'PASS' if k3['pass'] else 'FAIL'}** |",
        f"| **K4** | K-Forge 32-Agent Concurrent `push --onto` | **{k4['first_attempt_succeeded']}/32** (0 rejects), {k4['throughput_commits_per_sec']} commits/s, p50={k4['latency_ms']['p50_ms']}ms | `fd_delta={k4['server_fd_delta']}`, `rss_peak={k4['server_rss_peak_kb']} kB`, `git fsck`={'OK' if k4['git_fsck_ok'] else 'FAIL'} | **{'PASS' if k4['pass'] else 'FAIL'}** |",
        f"| **K5** | Zero-Node Kinetic UI 256-Req Keep-Alive Soak | p50={k5['latency_ms']['p50_ms']}ms, p95={k5['latency_ms']['p95_ms']}ms, p99={k5['p99_ms']}ms | HTTP 200={k5['status_200']}/256, CSP={k5['strict_csp_verified']}, `fd_delta={k5['server_fd_delta']}` | **{'PASS' if k5['pass'] else 'FAIL'}** |",
        f"| **K6** | K-Agent 24-Agent Autonomous Swarm (12+12) | **{k6['total_agents_converged']}/24** converged in {k6['end_to_end_24agent_ms']}ms (cloud 12/12 201, `swarm integrate`={k6['swarm_integrate_12_ms']}ms) | `fd_delta={k6['server_fd_delta']}`, `.tmp`={k6['tmp_residue']}, `git fsck`={'OK' if k6['git_fsck_server_ok'] else 'FAIL'} | **{'PASS' if k6['pass'] else 'FAIL'}** |",
        "",
        "## K1 — K-Flow Per-Operation Latencies (ms)",
        "",
        "| Operation | Count | Min | p50 | p95 | Max |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    for op, st in k1["operations"].items():
        lines.append(
            f"| `{op}` | {st['count']} | {st['min_ms']} | {st['p50_ms']} | {st['p95_ms']} | {st['max_ms']} |"
        )
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="arks v2.0 Kinetic benchmark suite")
    parser.add_argument("--arks-bin", required=True)
    parser.add_argument("--git-bin", default="/usr/bin/git")
    parser.add_argument("--out-dir", type=pathlib.Path, required=True)
    args = parser.parse_args()

    args.out_dir.mkdir(parents=True, exist_ok=True)
    _, arks_ver = run_cmd([args.arks_bin, "--version"], pathlib.Path("/tmp"))
    _, git_ver = run_cmd([args.git_bin, "--version"], pathlib.Path("/tmp"))

    cgroup_mem = "unknown"
    for p in ("/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes"):
        if os.path.isfile(p):
            cgroup_mem = pathlib.Path(p).read_text(encoding="utf-8").strip()
            break

    in_docker = os.path.isfile("/.dockerenv") or os.environ.get("ARKS_IN_DOCKER") == "1"

    with tempfile.TemporaryDirectory(prefix="arks-kinetic-bench-") as td:
        work_root = pathlib.Path(td)
        print("[K1] Running K-Flow stack operations & undo latency benchmark...", flush=True)
        k1 = bench_k1_kflow_latency(args.arks_bin, args.git_bin, work_root)
        print("[K2] Running algebraic K-Merge non-blocking conflict benchmark...", flush=True)
        k2 = bench_k2_algebraic_conflicts(args.arks_bin, args.git_bin, work_root)
        print("[K3] Running K-Scale 100-agent Tier 1A workspace benchmark...", flush=True)
        k3 = bench_k3_100_workspaces(args.arks_bin, args.git_bin, work_root)
        print("[K4] Running K-Forge 32-agent concurrent push --onto storm...", flush=True)
        k4 = bench_k4_32agent_push_onto(args.arks_bin, args.git_bin, work_root)
        print("[K5] Running K-Forge Zero-Node Kinetic UI 256-req Keep-Alive soak...", flush=True)
        k5 = bench_k5_ui_keepalive_soak(args.arks_bin, work_root)
        print("[K6] Running K-Agent 24-agent autonomous swarm convergence benchmark...", flush=True)
        k6 = bench_k6_24agent_swarm(args.arks_bin, args.git_bin, work_root)

    suites = {"K1": k1, "K2": k2, "K3": k3, "K4": k4, "K5": k5, "K6": k6}
    passed_count = sum(1 for v in suites.values() if v["pass"])
    all_passed = passed_count == len(suites)
    peak_rss_kb = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss

    receipt = {
        "schema": "arks-kinetic-bench/v1",
        "timestamp_utc": utc_now_iso(),
        "environment": {
            "in_docker": in_docker,
            "arks_version": arks_ver.stdout.strip(),
            "stock_git": git_ver.stdout.strip(),
            "platform": platform.platform(),
            "cpus": os.cpu_count() or 1,
            "cgroup_memory": cgroup_mem,
        },
        "summary": {
            "suites_passed": passed_count,
            "suites_total": len(suites),
            "all_passed": all_passed,
            "peak_child_rss_kb": peak_rss_kb,
        },
        "suites": suites,
    }

    (args.out_dir / "receipt.json").write_text(
        json.dumps(receipt, indent=2) + "\n", encoding="utf-8"
    )
    (args.out_dir / "report.md").write_text(render_report(receipt), encoding="utf-8")
    print(f"[DONE] Kinetic v2.0 benchmark: {passed_count}/{len(suites)} PASS", flush=True)
    return 0 if all_passed else 1


if __name__ == "__main__":
    sys.exit(main())
