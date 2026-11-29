#!/usr/bin/env python3
"""Overload-inevitable stress, backpressure, and chaos test runner for arks.

Stdlib-only Python 3 harness implementing Phase 1-2 scenarios defined in
`.spec/sot/stress-overload-verification.sot.md`:
  - S1: Multi-agent local `.git` contention storm (3-way comparison:
        stock git shared vs arks shared vs arks coordinated worktrees + lease)
  - S2: `arks serve` HTTP connection saturation (2.5x cap), Slowloris dribble,
        and oversized / gzip-bomb 413 defense + post-storm FD/health recovery
  - S3: All-in-one Forge mixed write storm (heterogeneous ForgeStoreTx writes
        + concurrent Smart-HTTP pushes + LFS PUT/GET + in-process SSH + readers)
        with strict zero-lost-updates and `git fsck --full --strict` verification
  - S5: Chaos & failure injection (S5a SIGKILL mid-storm crash recovery,
        S5b ENOSPC full-disk fail-closed, S5c RLIMIT_NOFILE=128 FD exhaustion,
        S5d live SIGHUP reload storm)

Emits `receipt.json` (schema `arks-stress-receipt/v1`), `telemetry.csv`, and
`report.md`. Never fabricates PASS or smooths away failures.
"""

from __future__ import annotations

import argparse
import collections
import concurrent.futures
import csv
import datetime as dt
import gzip
import hashlib
import http.client
import json
import os
import pathlib
import random
import re
import resource
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

GIT_ENV_BASE = {
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_AUTHOR_NAME": "StressBot",
    "GIT_AUTHOR_EMAIL": "stress@example.com",
    "GIT_COMMITTER_NAME": "StressBot",
    "GIT_COMMITTER_EMAIL": "stress@example.com",
    "GIT_TERMINAL_PROMPT": "0",
}


def now_utc() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    k = (len(ordered) - 1) * (pct / 100.0)
    f = int(k)
    c = min(f + 1, len(ordered) - 1)
    if f == c:
        return round(ordered[f], 2)
    return round(ordered[f] + (ordered[c] - ordered[f]) * (k - f), 2)


def run_cmd(
    cmd: list[str],
    *,
    cwd: pathlib.Path | None = None,
    env: dict[str, str] | None = None,
    timeout: float = 120.0,
) -> tuple[int, str, str]:
    merged_env = dict(os.environ)
    merged_env.update(GIT_ENV_BASE)
    if env:
        merged_env.update(env)
    try:
        proc = subprocess.run(
            cmd,
            cwd=str(cwd) if cwd else None,
            env=merged_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )
        return proc.returncode, proc.stdout, proc.stderr
    except subprocess.TimeoutExpired:
        return 124, "", "timeout"


def run_cmd_measured(
    cmd: list[str],
    *,
    cwd: pathlib.Path | None = None,
    env: dict[str, str] | None = None,
    timeout: float = 300.0,
) -> tuple[int, str, str, float, int]:
    """Run cmd returning (rc, stdout, stderr, wall_ms, child_max_rss_kb) via os.wait4."""
    merged_env = dict(os.environ)
    merged_env.update(GIT_ENV_BASE)
    if env:
        merged_env.update(env)
    t0 = time.monotonic()
    with tempfile.TemporaryFile() as out_f, tempfile.TemporaryFile() as err_f:
        proc = subprocess.Popen(
            cmd,
            cwd=str(cwd) if cwd else None,
            env=merged_env,
            stdout=out_f,
            stderr=err_f,
        )
        timed_out = threading.Event()

        def killer() -> None:
            timed_out.set()
            try:
                proc.kill()
            except OSError:
                pass

        timer = threading.Timer(timeout, killer)
        timer.start()
        try:
            _, status, rusage = os.wait4(proc.pid, 0)
        finally:
            timer.cancel()
        wall_ms = round((time.monotonic() - t0) * 1000.0, 2)
        rc = 124 if timed_out.is_set() else os.waitstatus_to_exitcode(status)
        proc.returncode = rc
        max_rss_kb = int(getattr(rusage, "ru_maxrss", 0))
        out_f.seek(0)
        err_f.seek(0)
        out_txt = out_f.read().decode("utf-8", errors="replace")
        err_txt = err_f.read().decode("utf-8", errors="replace")
        return rc, out_txt, err_txt, wall_ms, max_rss_kb


def read_proc_metrics(pid: int) -> tuple[int, int, int]:
    """Return (rss_kb, open_fds, threads) for pid on Linux."""
    rss_kb = 0
    threads = 0
    open_fds = 0
    try:
        status = pathlib.Path(f"/proc/{pid}/status").read_text(encoding="utf-8")
        m_rss = re.search(r"^VmRSS:\s+(\d+)\s+kB", status, re.MULTILINE)
        if m_rss:
            rss_kb = int(m_rss.group(1))
        m_thr = re.search(r"^Threads:\s+(\d+)", status, re.MULTILINE)
        if m_thr:
            threads = int(m_thr.group(1))
    except OSError:
        pass
    try:
        open_fds = len(os.listdir(f"/proc/{pid}/fd"))
    except OSError:
        pass
    return rss_kb, open_fds, threads


class TelemetrySampler:
    def __init__(self, pid: int, scenario: str, sink: list[dict], interval: float = 0.5):
        self.pid = pid
        self.scenario = scenario
        self.sink = sink
        self.interval = interval
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self.rss_before_kb, self.fd_before, _ = read_proc_metrics(pid)
        self.rss_peak_kb = self.rss_before_kb
        self.fd_peak = self.fd_before
        self.threads_peak = 0

    def start(self) -> None:
        self._thread.start()

    def _run(self) -> None:
        while not self._stop.is_set():
            rss_kb, fds, threads = read_proc_metrics(self.pid)
            self.rss_peak_kb = max(self.rss_peak_kb, rss_kb)
            self.fd_peak = max(self.fd_peak, fds)
            self.threads_peak = max(self.threads_peak, threads)
            self.sink.append(
                {
                    "ts_utc": now_utc(),
                    "scenario": self.scenario,
                    "rss_kb": rss_kb,
                    "open_fds": fds,
                    "threads": threads,
                }
            )
            self._stop.wait(self.interval)

    def stop(self) -> dict:
        self._stop.set()
        self._thread.join(timeout=3.0)
        rss_after_kb, fd_after, threads_after = read_proc_metrics(self.pid)
        return {
            "fd_before": self.fd_before,
            "fd_peak": self.fd_peak,
            "fd_after": fd_after,
            "fd_delta": fd_after - self.fd_before,
            "rss_before_kb": self.rss_before_kb,
            "rss_peak_kb": self.rss_peak_kb,
            "rss_after_kb": rss_after_kb,
            "threads_peak": self.threads_peak,
            "threads_after": threads_after,
        }


def find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def wait_healthz(port: int, timeout: float = 15.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=1.5)
            conn.request("GET", "/healthz")
            resp = conn.getresponse()
            body = resp.read().decode("utf-8", errors="replace")
            conn.close()
            if resp.status == 200 and "ok" in body:
                return True
        except Exception:
            pass
        time.sleep(0.15)
    return False


def check_repo_integrity(git_bin: str, git_dir: pathlib.Path) -> dict:
    rc, out, err = run_cmd([git_bin, f"--git-dir={git_dir}", "fsck", "--full", "--strict"], timeout=60.0)
    orphan_locks = []
    orphan_tmps = []
    if git_dir.exists():
        for root, _, files in os.walk(git_dir):
            for fname in files:
                rel = os.path.relpath(os.path.join(root, fname), git_dir)
                if fname.endswith(".lock"):
                    orphan_locks.append(rel)
                elif ".tmp" in fname:
                    orphan_tmps.append(rel)
    return {
        "fsck_ok": rc == 0,
        "fsck_rc": rc,
        "fsck_stderr": err.strip()[:400],
        "orphan_locks": len(orphan_locks),
        "orphan_tmps": len(orphan_tmps),
        "orphan_lock_samples": orphan_locks[:5],
        "orphan_tmp_samples": orphan_tmps[:5],
    }


def seed_repo(bin_path: str, work_dir: pathlib.Path, *, bare_path: pathlib.Path | None = None) -> None:
    work_dir.mkdir(parents=True, exist_ok=True)
    rc, _, err = run_cmd([bin_path, "init", "-q", "-b", "main"], cwd=work_dir)
    if rc != 0:
        raise RuntimeError(f"seed init failed: {err}")
    (work_dir / "README.md").write_text("# arks stress seed\n", encoding="utf-8")
    rc, _, err = run_cmd([bin_path, "add", "README.md"], cwd=work_dir)
    if rc != 0:
        raise RuntimeError(f"seed add failed: {err}")
    rc, _, err = run_cmd([bin_path, "commit", "-q", "-m", "seed initial commit"], cwd=work_dir)
    if rc != 0:
        raise RuntimeError(f"seed commit failed: {err}")
    if bare_path is not None:
        rc, _, err = run_cmd([bin_path, "clone", "-q", "--bare", str(work_dir), str(bare_path)])
        if rc != 0:
            raise RuntimeError(f"seed bare clone failed: {err}")


# ---------------------------------------------------------------------------
# S1: Multi-Agent Local .git Contention Storm (3-way controlled comparison)
# ---------------------------------------------------------------------------
def run_s1_wave(
    *,
    mode: str,
    workers: int,
    arks_bin: str,
    git_bin: str,
    tmp_root: pathlib.Path,
) -> dict:
    wave_dir = tmp_root / f"s1-{mode}-{workers}"
    repo_dir = wave_dir / "repo"
    tool = git_bin if mode == "stock_git_shared" else arks_bin
    seed_repo(tool, repo_dir)

    worktrees_dir = wave_dir / "worktrees"
    if mode == "arks_coordinated_worktrees":
        worktrees_dir.mkdir(parents=True, exist_ok=True)
        for i in range(workers):
            wt = worktrees_dir / f"wt-{i}"
            rc, _, err = run_cmd(
                [arks_bin, "worktree", "add", "-q", "-b", f"agent-{i}", str(wt), "HEAD"],
                cwd=repo_dir,
            )
            if rc != 0:
                raise RuntimeError(f"worktree add {i} failed: {err}")

    barrier = threading.Barrier(workers)
    latencies_ms: list[float] = []
    outcomes = collections.Counter()
    sample_errors: list[str] = []
    lock = threading.Lock()

    def worker_fn(idx: int) -> None:
        barrier.wait()
        t0 = time.monotonic()
        if mode == "arks_coordinated_worktrees":
            wt = worktrees_dir / f"wt-{idx}"
            (wt / f"agent_{idx}.txt").write_text(f"payload from agent {idx}\n", encoding="utf-8")
            rc1, _, err1 = run_cmd([arks_bin, "add", f"agent_{idx}.txt"], cwd=wt)
            if rc1 != 0:
                dt_ms = (time.monotonic() - t0) * 1000.0
                with lock:
                    latencies_ms.append(dt_ms)
                    outcomes["lock_err" if "lock" in err1.lower() else "other_err"] += 1
                    if len(sample_errors) < 5:
                        sample_errors.append(f"add: {err1.strip()[:160]}")
                return
            rc2, _, err2 = run_cmd([arks_bin, "commit", "-q", "-m", f"agent {idx} commit"], cwd=wt)
            if rc2 != 0:
                dt_ms = (time.monotonic() - t0) * 1000.0
                with lock:
                    latencies_ms.append(dt_ms)
                    outcomes["lock_err" if "lock" in err2.lower() else "other_err"] += 1
                    if len(sample_errors) < 5:
                        sample_errors.append(f"commit: {err2.strip()[:160]}")
                return
            # Also exercise durable lease grant/release coordination on per-agent ref
            res_id = f"refs/heads/agent-{idx}"
            holder = f"agent-{idx}"
            rc_g, _, err_g = run_cmd(
                [arks_bin, "lease", "grant", res_id, "--holder", holder, "--ttl-secs", "30"],
                cwd=wt,
            )
            if rc_g == 0:
                run_cmd([arks_bin, "lease", "release", res_id, "--holder", holder], cwd=wt)
            else:
                with lock:
                    outcomes["lease_contention"] += 1
            rc3, _, _ = run_cmd([arks_bin, "status", "--porcelain"], cwd=wt)
            dt_ms = (time.monotonic() - t0) * 1000.0
            with lock:
                latencies_ms.append(dt_ms)
                outcomes["ok" if rc3 == 0 else "other_err"] += 1
        else:
            fname = f"shared_{idx}.txt"
            (repo_dir / fname).write_text(f"shared contention {idx}\n", encoding="utf-8")
            rc1, _, err1 = run_cmd([tool, "add", fname], cwd=repo_dir)
            if rc1 != 0:
                dt_ms = (time.monotonic() - t0) * 1000.0
                with lock:
                    latencies_ms.append(dt_ms)
                    low = err1.lower()
                    cat = "lock_err" if ("lock" in low or "exists" in low) else "other_err"
                    outcomes[cat] += 1
                    if len(sample_errors) < 5:
                        sample_errors.append(f"add: {err1.strip()[:160]}")
                return
            rc2, out2, err2 = run_cmd([tool, "commit", "-q", "-m", f"shared {idx}"], cwd=repo_dir)
            dt_ms = (time.monotonic() - t0) * 1000.0
            with lock:
                latencies_ms.append(dt_ms)
                if rc2 == 0:
                    outcomes["ok"] += 1
                else:
                    combined = (err2.strip() or out2.strip())
                    low = combined.lower()
                    if "lock" in low or "exists" in low or "cannot lock" in low:
                        cat = "lock_err"
                    elif "ref update rejected" in low or "expected" in low and "found" in low:
                        cat = "ref_cas_err"
                    elif "nothing to commit" in low or "nothing added to commit" in low:
                        cat = "nothing_to_commit"
                    else:
                        cat = "other_err"
                    outcomes[cat] += 1
                    if len(sample_errors) < 5:
                        sample_errors.append(f"commit: {combined[:160]}")

    t_start = time.monotonic()
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as ex:
        futs = [ex.submit(worker_fn, i) for i in range(workers)]
        for f in futs:
            f.result()
    wall_secs = max(time.monotonic() - t_start, 0.001)

    integrity = check_repo_integrity(git_bin, repo_dir / ".git")
    ok_n = outcomes["ok"]
    return {
        "mode": mode,
        "workers": workers,
        "wall_secs": round(wall_secs, 3),
        "succeeded": ok_n,
        "success_rate_pct": round((ok_n / workers) * 100.0, 1),
        "commits_per_sec": round(ok_n / wall_secs, 2),
        "lock_errors": outcomes["lock_err"],
        "ref_cas_errors": outcomes["ref_cas_err"],
        "nothing_to_commit": outcomes["nothing_to_commit"],
        "lease_contention": outcomes["lease_contention"],
        "other_errors": outcomes["other_errors"] if "other_errors" in outcomes else outcomes["other_err"],
        "p50_ms": percentile(latencies_ms, 50),
        "p95_ms": percentile(latencies_ms, 95),
        "p99_ms": percentile(latencies_ms, 99),
        "integrity": integrity,
        "sample_errors": sample_errors,
    }


def run_s1_local_contention(profile: str, arks_bin: str, git_bin: str, tmp_root: pathlib.Path) -> dict:
    waves = [16, 32] if profile == "quick" else [25, 50, 100]
    results = []
    all_fsck_ok = True
    all_orphans_zero = True
    coordinated_100pct = True

    for w in waves:
        for mode in ("stock_git_shared", "arks_shared", "arks_coordinated_worktrees"):
            print(f"  [S1] wave workers={w} mode={mode} ...", flush=True)
            res = run_s1_wave(mode=mode, workers=w, arks_bin=arks_bin, git_bin=git_bin, tmp_root=tmp_root)
            results.append(res)
            if not res["integrity"]["fsck_ok"]:
                all_fsck_ok = False
            if res["integrity"]["orphan_locks"] > 0 or res["integrity"]["orphan_tmps"] > 0:
                all_orphans_zero = False
            if mode == "arks_coordinated_worktrees" and res["succeeded"] < w:
                coordinated_100pct = False
            print(
                f"       ok={res['succeeded']}/{w} ({res['success_rate_pct']}%) "
                f"lock_err={res['lock_errors']} wall={res['wall_secs']}s "
                f"p95={res['p95_ms']}ms fsck={res['integrity']['fsck_ok']}",
                flush=True,
            )

    return {
        "scenario": "S1_local_git_contention",
        "waves": results,
        "invariants": {
            "all_git_fsck_ok": all_fsck_ok,
            "zero_orphan_files": all_orphans_zero,
            "coordinated_worktrees_100pct": coordinated_100pct,
        },
        "pass": all_fsck_ok and all_orphans_zero and coordinated_100pct,
    }


# ---------------------------------------------------------------------------
# S2: arks serve Connection Saturation (2.5x cap), Slowloris, & 413 Bombs
# ---------------------------------------------------------------------------
def run_s2_http_saturation(
    profile: str,
    arks_bin: str,
    git_bin: str,
    tmp_root: pathlib.Path,
    telemetry_sink: list[dict],
) -> dict:
    s2_dir = tmp_root / "s2-http"
    seed = s2_dir / "seed"
    bare = s2_dir / "repo.git"
    seed_repo(arks_bin, seed, bare_path=bare)

    cap = 32 if profile == "quick" else 64
    flood_clients = 128 if profile == "quick" else 256
    reqs_per_client = 5
    slowloris_clients = 24 if profile == "quick" else 48
    bomb_clients = 8 if profile == "quick" else 16
    max_body = 2 * 1024 * 1024  # 2 MiB explicit cap for fast 413 testing

    port = find_free_port()
    srv_env = dict(os.environ)
    srv_env["ARKS_HTTP_MAX_CONCURRENCY"] = str(cap)
    srv_env["ARKS_HTTP_MAX_BODY_BYTES"] = str(max_body)
    srv_env["ARKS_HTTP_HEADER_TIMEOUT_SECS"] = "2"
    srv_log = (s2_dir / "serve.log").open("w", encoding="utf-8")
    proc = subprocess.Popen(
        [arks_bin, "serve", "--no-forge", "--no-ssh", "--listen", f"127.0.0.1:{port}", str(bare)],
        env=srv_env,
        stdout=srv_log,
        stderr=subprocess.STDOUT,
    )

    try:
        if not wait_healthz(port):
            raise RuntimeError("S2: arks serve failed to become healthy")
        sampler = TelemetrySampler(proc.pid, "S2", telemetry_sink, interval=0.25)
        sampler.start()

        status_counts = collections.Counter()
        retry_after_503 = 0
        latencies_ms: list[float] = []
        bomb_counts = collections.Counter()
        slowloris_stats = collections.Counter()
        lock = threading.Lock()
        paths = [
            "/info/refs?service=git-upload-pack",
            "/",
            "/healthz",
            "/metrics",
            "/info/refs?service=git-upload-pack",
        ]

        # Prepare raw oversized payload (2.5 MiB > 2 MiB) & gzip bomb (compresses 3 MiB zeros -> ~3 KiB)
        raw_oversize = b"A" * (max_body + 512 * 1024)
        gzip_bomb = gzip.compress(b"\x00" * (max_body + 1024 * 1024), compresslevel=9)

        # Stage 1: Slowloris sockets connect and pin 75% of cap before flood/bombs fire
        slowloris_connected = threading.Barrier(slowloris_clients + 1, timeout=15.0)
        flood_go = threading.Barrier(flood_clients + bomb_clients + 1, timeout=15.0)

        def flood_worker(_idx: int) -> None:
            nonlocal retry_after_503
            try:
                flood_go.wait()
            except threading.BrokenBarrierError:
                pass
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=8.0)
            try:
                for p in paths[:reqs_per_client]:
                    t0 = time.monotonic()
                    try:
                        conn.request("GET", p, headers={"Connection": "keep-alive"})
                        resp = conn.getresponse()
                        resp.read()
                        dt_ms = (time.monotonic() - t0) * 1000.0
                        ra = resp.getheader("Retry-After")
                        with lock:
                            status_counts[str(resp.status)] += 1
                            latencies_ms.append(dt_ms)
                            if resp.status == 503 and ra:
                                retry_after_503 += 1
                        if resp.status in (408, 413, 503):
                            conn.close()
                            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=8.0)
                    except Exception:
                        with lock:
                            status_counts["conn_err"] += 1
                        conn.close()
                        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=8.0)
            finally:
                conn.close()

        def slowloris_worker(_idx: int) -> None:
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            s.settimeout(4.0)
            entered_barrier = False
            try:
                s.connect(("127.0.0.1", port))
                partial = b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Slow: "
                s.sendall(partial)
                try:
                    slowloris_connected.wait()
                    entered_barrier = True
                except threading.BrokenBarrierError:
                    entered_barrier = True
                # Dribble 1 byte every 0.25s for 3.0s (> ARKS_HTTP_HEADER_TIMEOUT_SECS=2)
                for _ in range(12):
                    time.sleep(0.25)
                    try:
                        s.sendall(b"a")
                    except OSError:
                        head = b""
                        try:
                            head = s.recv(256)
                        except OSError:
                            pass
                        with lock:
                            if b"408" in head:
                                slowloris_stats["evicted_408"] += 1
                            elif b"503" in head:
                                slowloris_stats["rejected_503"] += 1
                            else:
                                slowloris_stats["server_closed"] += 1
                        return
                # Attempt to finish headers after exceeding cumulative deadline
                try:
                    s.sendall(b"\r\n\r\n")
                except OSError:
                    pass
                head = b""
                try:
                    head = s.recv(256)
                except OSError:
                    pass
                with lock:
                    if b"408" in head:
                        slowloris_stats["evicted_408"] += 1
                    elif b"503" in head:
                        slowloris_stats["rejected_503"] += 1
                    elif b"200" in head:
                        slowloris_stats["completed_200"] += 1
                    else:
                        slowloris_stats["server_closed"] += 1
            except Exception:
                if not entered_barrier:
                    try:
                        slowloris_connected.wait()
                    except threading.BrokenBarrierError:
                        pass
                with lock:
                    slowloris_stats["socket_err"] += 1
            finally:
                s.close()

        def bomb_worker(idx: int) -> None:
            try:
                flood_go.wait()
            except threading.BrokenBarrierError:
                pass
            is_gzip = (idx % 2) == 1
            kind = "gzip" if is_gzip else "raw"
            payload = gzip_bomb if is_gzip else raw_oversize
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            s.settimeout(10.0)
            try:
                s.connect(("127.0.0.1", port))
                hdr = (
                    f"POST /git-upload-pack HTTP/1.1\r\n"
                    f"Host: 127.0.0.1:{port}\r\n"
                    f"Content-Type: application/x-git-upload-pack-request\r\n"
                    f"{'Content-Encoding: gzip\r\n' if is_gzip else ''}"
                    f"Content-Length: {len(payload)}\r\n"
                    f"Connection: close\r\n\r\n"
                ).encode("ascii")
                try:
                    s.sendall(hdr + payload)
                except (BrokenPipeError, ConnectionResetError):
                    # Server may send early 413/503 and close before all 2.5 MiB is sent
                    pass
                head = b""
                try:
                    head = s.recv(512)
                except OSError:
                    pass
                m = re.match(rb"HTTP/\d\.\d\s+(\d{3})", head)
                key = f"{kind}_{m.group(1).decode('ascii')}" if m else f"{kind}_early_reset"
                with lock:
                    bomb_counts[key] += 1
            except Exception:
                with lock:
                    bomb_counts[f"{kind}_err"] += 1
            finally:
                s.close()

        t_start = time.monotonic()
        total_threads = flood_clients + slowloris_clients + bomb_clients
        print(
            f"  [S2] firing cap={cap} | header_timeout=2s | slowloris={slowloris_clients} "
            f"+ barrier burst flood={flood_clients}x{reqs_per_client} + bombs={bomb_clients} ...",
            flush=True,
        )
        with concurrent.futures.ThreadPoolExecutor(max_workers=total_threads) as ex:
            slow_futs = [ex.submit(slowloris_worker, i) for i in range(slowloris_clients)]
            try:
                slowloris_connected.wait()
            except threading.BrokenBarrierError:
                pass
            # Brief settle so server accept loop spawns Slowloris worker threads
            time.sleep(0.15)
            burst_futs = [ex.submit(bomb_worker, i) for i in range(bomb_clients)]
            burst_futs.extend(ex.submit(flood_worker, i) for i in range(flood_clients))
            try:
                flood_go.wait()
            except threading.BrokenBarrierError:
                pass
            for f in slow_futs + burst_futs:
                f.result()
        storm_secs = round(time.monotonic() - t_start, 3)

        # Wait > KEEP_ALIVE_IDLE_SECS (5s) + header read timeout to verify clean FD drain
        time.sleep(6.5)
        alive = proc.poll() is None
        post_health = wait_healthz(port, timeout=3.0) if alive else False
        telemetry = sampler.stop()
        integrity = check_repo_integrity(git_bin, bare)

        n_503 = status_counts["503"]
        n_5xx_unexpected = sum(v for k, v in status_counts.items() if k.startswith("5") and k != "503")
        bombs_413_or_503 = sum(
            v for k, v in bomb_counts.items() if k.endswith("_413") or k.endswith("_503")
        )
        bombs_200 = sum(v for k, v in bomb_counts.items() if k.endswith("_200"))
        slowloris_evicted = (
            slowloris_stats["evicted_408"]
            + slowloris_stats["rejected_503"]
            + slowloris_stats["server_closed"]
        )

        invariants = {
            "server_survived": alive,
            "post_storm_healthz_200": post_health,
            "backpressure_503_triggered": n_503 > 0,
            "backpressure_503_has_retry_after": (n_503 > 0) and (retry_after_503 == n_503),
            "zero_unexpected_5xx": n_5xx_unexpected == 0,
            "bombs_blocked_zero_200": bombs_200 == 0 and bombs_413_or_503 > 0,
            "slowloris_evicted_zero_200": slowloris_stats["completed_200"] == 0
            and slowloris_evicted == slowloris_clients,
            "fd_delta_bounded": telemetry["fd_delta"] <= 4,
            "git_fsck_ok": integrity["fsck_ok"],
        }
        print(
            f"       storm={storm_secs}s status={dict(status_counts)} "
            f"bombs={dict(bomb_counts)} slowloris={dict(slowloris_stats)} "
            f"fd_delta={telemetry['fd_delta']} rss_peak={telemetry['rss_peak_kb']}kB",
            flush=True,
        )
        return {
            "scenario": "S2_http_saturation_slowloris_bombs",
            "config": {
                "max_concurrency_cap": cap,
                "max_body_bytes": max_body,
                "flood_clients": flood_clients,
                "reqs_per_client": reqs_per_client,
                "slowloris_clients": slowloris_clients,
                "bomb_clients": bomb_clients,
            },
            "storm_secs": storm_secs,
            "status_counts": dict(status_counts),
            "retry_after_503_count": retry_after_503,
            "slowloris": dict(slowloris_stats),
            "bombs": dict(bomb_counts),
            "p50_ms": percentile(latencies_ms, 50),
            "p95_ms": percentile(latencies_ms, 95),
            "p99_ms": percentile(latencies_ms, 99),
            "telemetry": telemetry,
            "integrity": integrity,
            "invariants": invariants,
            "pass": all(invariants.values()),
        }
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        srv_log.close()


# ---------------------------------------------------------------------------
# S3: All-in-One Forge Mixed Write Storm (Zero Lost Updates)
# ---------------------------------------------------------------------------
def http_form_post(port: int, path: str, form_body: str, timeout: float = 15.0) -> int:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        conn.request(
            "POST",
            path,
            body=form_body.encode("utf-8"),
            headers={"Content-Type": "application/x-www-form-urlencoded"},
        )
        resp = conn.getresponse()
        resp.read()
        return resp.status
    except Exception:
        return -1
    finally:
        conn.close()


def run_s3_allinone_forge_storm(
    profile: str,
    arks_bin: str,
    git_bin: str,
    tmp_root: pathlib.Path,
    telemetry_sink: list[dict],
) -> dict:
    s3_dir = tmp_root / "s3-allinone"
    seed = s3_dir / "seed"
    bare = s3_dir / "repo.git"
    seed_repo(arks_bin, seed, bare_path=bare)

    # Ephemeral SSH keys for in-process SSH storm
    ssh_host = s3_dir / "host_ed25519"
    ssh_client = s3_dir / "client_ed25519"
    auth_keys = s3_dir / "authorized_keys"
    run_cmd(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(ssh_host)])
    run_cmd(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(ssh_client)])
    shutil.copyfile(f"{ssh_client}.pub", auth_keys)

    http_port = find_free_port()
    ssh_port = find_free_port()

    forge_per_type = 30 if profile == "quick" else 60  # 90 vs 180 concurrent Forge writers
    push_clients = 12 if profile == "quick" else 24
    lfs_clients = 12 if profile == "quick" else 24
    ssh_clients = 8 if profile == "quick" else 16
    read_clients = 48 if profile == "quick" else 96

    # Prepare per-push client clones BEFORE the storm so storm measures server/push contention
    push_clones_dir = s3_dir / "push-clones"
    push_clones_dir.mkdir(parents=True, exist_ok=True)
    for i in range(push_clients):
        cl = push_clones_dir / f"c-{i}"
        rc, _, err = run_cmd([arks_bin, "clone", "-q", str(bare), str(cl)])
        if rc != 0:
            raise RuntimeError(f"S3 prepare clone {i} failed: {err}")
        if i % 2 == 0:
            # Disjoint branch push
            run_cmd([arks_bin, "checkout", "-q", "-b", f"stress-branch-{i}"], cwd=cl)
        (cl / f"push_{i}.txt").write_text(f"push payload {i}\n", encoding="utf-8")
        run_cmd([arks_bin, "add", f"push_{i}.txt"], cwd=cl)
        run_cmd([arks_bin, "commit", "-q", "-m", f"push commit {i}"], cwd=cl)
        run_cmd(
            [arks_bin, "remote", "set-url", "origin", f"http://127.0.0.1:{http_port}/repo.git"],
            cwd=cl,
        )

    srv_env = dict(os.environ)
    srv_env["ARKS_HTTP_MAX_CONCURRENCY"] = "256"
    srv_log = (s3_dir / "serve.log").open("w", encoding="utf-8")
    proc = subprocess.Popen(
        [
            arks_bin,
            "serve",
            "--no-forge",
            "--listen",
            f"127.0.0.1:{http_port}",
            "--ssh-listen",
            f"127.0.0.1:{ssh_port}",
            "--ssh-host-key",
            str(ssh_host),
            "--authorized-keys",
            str(auth_keys),
            str(bare),
        ],
        env=srv_env,
        stdout=srv_log,
        stderr=subprocess.STDOUT,
    )

    try:
        if not wait_healthz(http_port):
            raise RuntimeError("S3: arks serve failed to become healthy")

        # Seed issue #1 so concurrent comments have a valid target
        st_seed = http_form_post(http_port, "/issues", "title=SeedIssue&body=base")
        if st_seed != 303:
            raise RuntimeError(f"S3: seed issue failed with status {st_seed}")

        sampler = TelemetrySampler(proc.pid, "S3", telemetry_sink, interval=0.25)
        sampler.start()

        lock = threading.Lock()
        forge_stats = {
            "issues": collections.Counter(),
            "comments": collections.Counter(),
            "releases": collections.Counter(),
        }
        accepted_release_tags: list[str] = []
        push_stats = collections.Counter()
        pushed_disjoint_branches: list[str] = []
        lfs_stats = collections.Counter()
        ssh_stats = collections.Counter()
        read_stats = collections.Counter()
        forge_lat_ms: list[float] = []

        def forge_issue_worker(i: int) -> None:
            t0 = time.monotonic()
            st = http_form_post(http_port, "/issues", f"title=StressIssue+{i}&body=load+{i}")
            with lock:
                forge_lat_ms.append((time.monotonic() - t0) * 1000.0)
                forge_stats["issues"][str(st)] += 1

        def forge_comment_worker(i: int) -> None:
            t0 = time.monotonic()
            st = http_form_post(http_port, "/issues/1/comment", f"body=StressComment+{i}")
            with lock:
                forge_lat_ms.append((time.monotonic() - t0) * 1000.0)
                forge_stats["comments"][str(st)] += 1

        def forge_release_worker(i: int) -> None:
            tag = f"v0.99.{i}"
            t0 = time.monotonic()
            st = http_form_post(http_port, "/releases", f"tag={tag}&title=Rel+{i}&notes=stress")
            with lock:
                forge_lat_ms.append((time.monotonic() - t0) * 1000.0)
                forge_stats["releases"][str(st)] += 1
                if st == 303:
                    accepted_release_tags.append(tag)

        def push_worker(i: int) -> None:
            cl = push_clones_dir / f"c-{i}"
            branch = f"stress-branch-{i}" if i % 2 == 0 else "main"
            rc, _, err = run_cmd([arks_bin, "push", "-q", "origin", branch], cwd=cl, timeout=45.0)
            with lock:
                if rc == 0:
                    push_stats["ok_disjoint" if i % 2 == 0 else "ok_main"] += 1
                    if i % 2 == 0:
                        pushed_disjoint_branches.append(branch)
                else:
                    low = err.lower()
                    if "non-fast-forward" in low or "rejected" in low or "fetch first" in low:
                        push_stats["expected_non_ff"] += 1
                    elif "503" in low:
                        push_stats["backpressure_503"] += 1
                    else:
                        push_stats["other_err"] += 1

        def lfs_worker(i: int) -> None:
            # Half identical colliding OID, half distinct 512 KiB blobs
            blob = (b"COLLIDING-LFS-PAYLOAD-" * 24000) if (i % 2 == 0) else (f"UNIQUE-LFS-{i}-".encode() * 32000)
            oid = hashlib.sha256(blob).hexdigest()
            conn = http.client.HTTPConnection("127.0.0.1", http_port, timeout=15.0)
            try:
                batch = json.dumps(
                    {"operation": "upload", "transfers": ["basic"], "objects": [{"oid": oid, "size": len(blob)}]}
                ).encode("utf-8")
                conn.request(
                    "POST",
                    "/info/lfs/objects/batch",
                    body=batch,
                    headers={
                        "Content-Type": "application/vnd.git-lfs+json",
                        "Accept": "application/vnd.git-lfs+json",
                    },
                )
                r1 = conn.getresponse()
                r1.read()
                if r1.status == 503:
                    with lock:
                        lfs_stats["batch_503"] += 1
                    return
                if r1.status != 200:
                    with lock:
                        lfs_stats[f"batch_{r1.status}"] += 1
                    return
                conn.request("PUT", f"/info/lfs/objects/{oid}", body=blob)
                r2 = conn.getresponse()
                r2.read()
                if r2.status not in (200, 201):
                    with lock:
                        lfs_stats[f"put_{r2.status}"] += 1
                    return
                conn.request("GET", f"/info/lfs/objects/{oid}")
                r3 = conn.getresponse()
                got = r3.read()
                ok_sha = r3.status == 200 and hashlib.sha256(got).hexdigest() == oid
                with lock:
                    lfs_stats["ok_verified" if ok_sha else f"get_bad_{r3.status}"] += 1
            except Exception:
                with lock:
                    lfs_stats["conn_err"] += 1
            finally:
                conn.close()

        def ssh_worker(_i: int) -> None:
            ssh_cmd = (
                f"ssh -i {ssh_client} -o StrictHostKeyChecking=no "
                f"-o UserKnownHostsFile=/dev/null -o IdentitiesOnly=yes "
                f"-o ConnectTimeout=5 -p {ssh_port}"
            )
            rc, out, _ = run_cmd(
                [git_bin, "ls-remote", f"ssh://git@127.0.0.1:{ssh_port}/repo.git"],
                env={"GIT_SSH_COMMAND": ssh_cmd},
                timeout=20.0,
            )
            with lock:
                ssh_stats["ok" if (rc == 0 and "HEAD" in out) else "err"] += 1

        def read_worker(_i: int) -> None:
            conn = http.client.HTTPConnection("127.0.0.1", http_port, timeout=10.0)
            try:
                for path in ("/api/v1/issues", "/"):
                    conn.request("GET", path)
                    r = conn.getresponse()
                    body = r.read()
                    if r.status == 200 and path == "/api/v1/issues":
                        try:
                            json.loads(body.decode("utf-8"))
                            with lock:
                                read_stats["json_ok"] += 1
                        except Exception:
                            with lock:
                                read_stats["json_corrupt"] += 1
                    else:
                        with lock:
                            read_stats[f"status_{r.status}"] += 1
            except Exception:
                with lock:
                    read_stats["conn_err"] += 1
            finally:
                conn.close()

        print(
            f"  [S3] firing all-in-one storm: forge={forge_per_type * 3} writers | "
            f"push={push_clients} | lfs={lfs_clients} | ssh={ssh_clients} | readers={read_clients} ...",
            flush=True,
        )
        t_start = time.monotonic()
        total_w = forge_per_type * 3 + push_clients + lfs_clients + ssh_clients + read_clients
        with concurrent.futures.ThreadPoolExecutor(max_workers=total_w) as ex:
            futs = []
            for i in range(forge_per_type):
                futs.append(ex.submit(forge_issue_worker, i))
                futs.append(ex.submit(forge_comment_worker, i))
                futs.append(ex.submit(forge_release_worker, i))
            for i in range(push_clients):
                futs.append(ex.submit(push_worker, i))
            for i in range(lfs_clients):
                futs.append(ex.submit(lfs_worker, i))
            for i in range(ssh_clients):
                futs.append(ex.submit(ssh_worker, i))
            for i in range(read_clients):
                futs.append(ex.submit(read_worker, i))
            for f in futs:
                f.result()
        storm_secs = round(time.monotonic() - t_start, 3)

        # Verify zero lost updates against persisted ForgeStore
        conn = http.client.HTTPConnection("127.0.0.1", http_port, timeout=10.0)
        conn.request("GET", "/api/v1/issues")
        ri = conn.getresponse()
        issues_data = json.loads(ri.read().decode("utf-8"))
        conn.request("GET", "/releases")
        rr = conn.getresponse()
        releases_html = rr.read().decode("utf-8", errors="replace")
        conn.close()

        accepted_issues = forge_stats["issues"]["303"]
        accepted_comments = forge_stats["comments"]["303"]
        accepted_releases = forge_stats["releases"]["303"]

        persisted_issues = len(issues_data)
        seed_issue = next((x for x in issues_data if x.get("id") == 1), {})
        persisted_comments = len(seed_issue.get("comments", []))
        missing_releases = [t for t in accepted_release_tags if t not in releases_html]

        lost_issues = (1 + accepted_issues) - persisted_issues
        lost_comments = accepted_comments - persisted_comments
        lost_releases = len(missing_releases)
        total_lost_updates = max(lost_issues, 0) + max(lost_comments, 0) + lost_releases

        # Verify all disjoint pushed branches actually resolve in bare repo
        missing_branches = []
        for br in pushed_disjoint_branches:
            rc_r, _, _ = run_cmd([git_bin, f"--git-dir={bare}", "rev-parse", "--verify", f"refs/heads/{br}"])
            if rc_r != 0:
                missing_branches.append(br)

        time.sleep(6.5)
        alive = proc.poll() is None
        post_health = wait_healthz(http_port, timeout=3.0) if alive else False
        telemetry = sampler.stop()
        integrity = check_repo_integrity(git_bin, bare)

        invariants = {
            "server_survived": alive,
            "post_storm_healthz_200": post_health,
            "zero_lost_updates": total_lost_updates == 0,
            "zero_corrupt_json_reads": read_stats["json_corrupt"] == 0,
            "all_pushed_branches_present": len(missing_branches) == 0,
            "git_fsck_ok": integrity["fsck_ok"],
            "zero_orphan_files": integrity["orphan_locks"] == 0 and integrity["orphan_tmps"] == 0,
            "fd_delta_bounded": telemetry["fd_delta"] <= 4,
        }
        print(
            f"       storm={storm_secs}s issues={accepted_issues}/{forge_per_type} "
            f"comments={accepted_comments}/{forge_per_type} releases={accepted_releases}/{forge_per_type} "
            f"lost_updates={total_lost_updates} push={dict(push_stats)} lfs={dict(lfs_stats)} "
            f"ssh={dict(ssh_stats)} fsck={integrity['fsck_ok']} fd_delta={telemetry['fd_delta']}",
            flush=True,
        )
        return {
            "scenario": "S3_allinone_forge_mixed_write_storm",
            "storm_secs": storm_secs,
            "forge_writes": {
                "target_per_type": forge_per_type,
                "issues": dict(forge_stats["issues"]),
                "comments": dict(forge_stats["comments"]),
                "releases": dict(forge_stats["releases"]),
                "persisted_issues": persisted_issues,
                "persisted_comments": persisted_comments,
                "missing_releases": len(missing_releases),
                "total_lost_updates": total_lost_updates,
                "p50_ms": percentile(forge_lat_ms, 50),
                "p95_ms": percentile(forge_lat_ms, 95),
                "p99_ms": percentile(forge_lat_ms, 99),
            },
            "push": dict(push_stats),
            "missing_pushed_branches": missing_branches,
            "lfs": dict(lfs_stats),
            "ssh": dict(ssh_stats),
            "readers": dict(read_stats),
            "telemetry": telemetry,
            "integrity": integrity,
            "invariants": invariants,
            "pass": all(invariants.values()),
        }
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        srv_log.close()


# ---------------------------------------------------------------------------
# S5: Chaos & Failure Injection (SIGKILL, ENOSPC, Low-FD, SIGHUP)
# ---------------------------------------------------------------------------
def run_s5_chaos(
    arks_bin: str,
    git_bin: str,
    tmp_root: pathlib.Path,
    enospc_dir: pathlib.Path | None,
) -> dict:
    s5_dir = tmp_root / "s5-chaos"
    s5_dir.mkdir(parents=True, exist_ok=True)

    # --- S5a: SIGKILL (-9) mid-storm crash recovery (3 cycles) ---
    print("  [S5a] SIGKILL (-9) mid-storm crash recovery (3 cycles) ...", flush=True)
    s5a_seed = s5_dir / "s5a-seed"
    s5a_bare = s5_dir / "s5a.git"
    seed_repo(arks_bin, s5a_seed, bare_path=s5a_bare)
    s5a_port = find_free_port()
    s5a_accepted = 0
    for cycle in range(3):
        log_f = (s5_dir / f"s5a-cycle-{cycle}.log").open("w", encoding="utf-8")
        p = subprocess.Popen(
            [arks_bin, "serve", "--no-forge", "--no-ssh", "--listen", f"127.0.0.1:{s5a_port}", str(s5a_bare)],
            stdout=log_f,
            stderr=subprocess.STDOUT,
        )
        assert wait_healthz(s5a_port), f"S5a cycle {cycle} server failed to start"
        acc_lock = threading.Lock()
        cycle_acc = 0

        def spam_issue(idx: int) -> None:
            nonlocal cycle_acc
            st = http_form_post(s5a_port, "/issues", f"title=CrashC{cycle}I{idx}&body=chaos", timeout=5.0)
            if st == 303:
                with acc_lock:
                    cycle_acc += 1

        with concurrent.futures.ThreadPoolExecutor(max_workers=32) as ex:
            futs = [ex.submit(spam_issue, i) for i in range(32)]
            time.sleep(0.12)
            p.send_signal(signal.SIGKILL)
            p.wait()
            for f in futs:
                f.result()
        log_f.close()
        s5a_accepted += cycle_acc

    # Restart cleanly and verify ForgeStore JSON parses & git fsck passes
    log_verify = (s5_dir / "s5a-verify.log").open("w", encoding="utf-8")
    pv = subprocess.Popen(
        [arks_bin, "serve", "--no-forge", "--no-ssh", "--listen", f"127.0.0.1:{s5a_port}", str(s5a_bare)],
        stdout=log_verify,
        stderr=subprocess.STDOUT,
    )
    try:
        s5a_restarted = wait_healthz(s5a_port, timeout=10.0)
        s5a_json_ok = False
        s5a_persisted = 0
        if s5a_restarted:
            conn = http.client.HTTPConnection("127.0.0.1", s5a_port, timeout=5.0)
            conn.request("GET", "/api/v1/issues")
            r = conn.getresponse()
            body = r.read().decode("utf-8", errors="replace")
            conn.close()
            if r.status == 200:
                arr = json.loads(body)
                s5a_json_ok = isinstance(arr, list)
                s5a_persisted = len(arr)
    finally:
        pv.terminate()
        pv.wait(timeout=5)
        log_verify.close()
    s5a_integrity = check_repo_integrity(git_bin, s5a_bare)
    s5a_pass = (
        s5a_restarted
        and s5a_json_ok
        and s5a_integrity["fsck_ok"]
        and s5a_integrity["orphan_tmps"] == 0
        and s5a_integrity["orphan_locks"] == 0
    )
    print(
        f"        restarted={s5a_restarted} json_ok={s5a_json_ok} "
        f"persisted={s5a_persisted} accepted_before_kill={s5a_accepted} "
        f"fsck={s5a_integrity['fsck_ok']} orphan_tmps={s5a_integrity['orphan_tmps']}",
        flush=True,
    )

    # --- S5b: ENOSPC full-disk fail-closed ---
    s5b_result: dict
    if enospc_dir and enospc_dir.is_dir():
        print(f"  [S5b] ENOSPC full-disk fail-closed on {enospc_dir} ...", flush=True)
        e_repo = enospc_dir / "enospc-repo"
        if e_repo.exists():
            shutil.rmtree(e_repo)
        seed_repo(arks_bin, e_repo)
        filler = enospc_dir / "fill.bin"
        try:
            with filler.open("wb") as f:
                chunk = os.urandom(256 * 1024)
                while True:
                    f.write(chunk)
        except OSError:
            pass
        # Attempt to add & commit a 2 MiB file while filesystem is 100% full
        big_file = e_repo / "big.bin"
        write_failed_early = False
        try:
            big_file.write_bytes(os.urandom(2 * 1024 * 1024))
        except OSError:
            write_failed_early = True
        rc_add, _, err_add = run_cmd([arks_bin, "add", "."], cwd=e_repo)
        rc_com, _, err_com = run_cmd([arks_bin, "commit", "-m", "enospc attempt"], cwd=e_repo)
        # Ensure neither crashed with signal (rc < 0)
        no_signal_crash = (rc_add >= 0) and (rc_com >= 0)
        failed_closed = write_failed_early or rc_add != 0 or rc_com != 0
        # Free space and verify pre-existing repo integrity via stock git fsck!
        if filler.exists():
            filler.unlink()
        if big_file.exists():
            big_file.unlink()
        e_integrity = check_repo_integrity(git_bin, e_repo / ".git")
        readme_intact = (e_repo / "README.md").read_text(encoding="utf-8") == "# arks stress seed\n"
        shutil.rmtree(e_repo, ignore_errors=True)
        s5b_result = {
            "executed": True,
            "failed_closed": failed_closed,
            "no_signal_crash": no_signal_crash,
            "readme_intact": readme_intact,
            "fsck_ok": e_integrity["fsck_ok"],
            "rc_add": rc_add,
            "rc_commit": rc_com,
            "pass": failed_closed and no_signal_crash and readme_intact and e_integrity["fsck_ok"],
        }
        print(
            f"        failed_closed={failed_closed} no_crash={no_signal_crash} "
            f"fsck={e_integrity['fsck_ok']} readme_intact={readme_intact}",
            flush=True,
        )
    else:
        s5b_result = {"executed": False, "skipped_reason": "no --enospc-dir small tmpfs provided", "pass": True}

    # --- S5c: RLIMIT_NOFILE=128 FD exhaustion survival ---
    print("  [S5c] RLIMIT_NOFILE=128 FD exhaustion survival ...", flush=True)
    s5c_seed = s5_dir / "s5c-seed"
    s5c_bare = s5_dir / "s5c.git"
    seed_repo(arks_bin, s5c_seed, bare_path=s5c_bare)
    s5c_port = find_free_port()
    s5c_log = (s5_dir / "s5c.log").open("w", encoding="utf-8")

    def set_low_nofile() -> None:
        resource.setrlimit(resource.RLIMIT_NOFILE, (128, 128))

    p_fd = subprocess.Popen(
        [arks_bin, "serve", "--no-forge", "--no-ssh", "--listen", f"127.0.0.1:{s5c_port}", str(s5c_bare)],
        stdout=s5c_log,
        stderr=subprocess.STDOUT,
        preexec_fn=set_low_nofile,
    )
    try:
        assert wait_healthz(s5c_port), "S5c server failed to start"
        # Open 180 simultaneous raw TCP sockets holding connections open briefly
        sockets: list[socket.socket] = []
        connected = 0
        for _ in range(180):
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            s.settimeout(1.0)
            try:
                s.connect(("127.0.0.1", s5c_port))
                s.sendall(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n")
                sockets.append(s)
                connected += 1
            except OSError:
                s.close()
        time.sleep(0.5)
        for s in sockets:
            try:
                s.close()
            except OSError:
                pass
        time.sleep(2.0)
        s5c_alive = p_fd.poll() is None
        s5c_rc = p_fd.poll()
        s5c_health = wait_healthz(s5c_port, timeout=5.0) if s5c_alive else False
        s5c_log.flush()
        s5c_log_tail = (s5_dir / "s5c.log").read_text(encoding="utf-8", errors="replace").strip()[-400:]
        s5c_result = {
            "nofile_limit": 128,
            "attempted_conns": 180,
            "connected": connected,
            "server_survived": s5c_alive,
            "exit_code": s5c_rc,
            "server_log_tail": s5c_log_tail,
            "post_recovery_healthz_200": s5c_health,
            "pass": s5c_alive and s5c_health,
        }
        print(
            f"        connected={connected}/180 survived={s5c_alive} rc={s5c_rc} healthz={s5c_health}",
            flush=True,
        )
    finally:
        if p_fd.poll() is None:
            p_fd.terminate()
            p_fd.wait(timeout=5)
        s5c_log.close()

    # --- S5d: Live SIGHUP reload storm ---
    print("  [S5d] Live SIGHUP reload storm under 24 concurrent clients ...", flush=True)
    s5d_port = find_free_port()
    s5d_log = (s5_dir / "s5d.log").open("w", encoding="utf-8")
    p_hup = subprocess.Popen(
        [arks_bin, "serve", "--no-forge", "--no-ssh", "--listen", f"127.0.0.1:{s5d_port}", str(s5c_bare)],
        stdout=s5d_log,
        stderr=subprocess.STDOUT,
    )
    try:
        assert wait_healthz(s5d_port), "S5d server failed to start"
        stop_ev = threading.Event()
        hup_stats = collections.Counter()
        h_lock = threading.Lock()

        def reader_loop() -> None:
            while not stop_ev.is_set():
                conn = http.client.HTTPConnection("127.0.0.1", s5d_port, timeout=3.0)
                try:
                    conn.request("GET", "/info/refs?service=git-upload-pack")
                    r = conn.getresponse()
                    r.read()
                    with h_lock:
                        hup_stats[str(r.status)] += 1
                except Exception:
                    with h_lock:
                        hup_stats["err"] += 1
                finally:
                    conn.close()

        threads = [threading.Thread(target=reader_loop) for _ in range(24)]
        for t in threads:
            t.start()
        sighups_sent = 0
        for _ in range(10):
            if p_hup.poll() is not None:
                break
            p_hup.send_signal(signal.SIGHUP)
            sighups_sent += 1
            time.sleep(0.25)
        stop_ev.set()
        for t in threads:
            t.join(timeout=5.0)
        s5d_alive = p_hup.poll() is None
        s5d_health = wait_healthz(s5d_port, timeout=3.0) if s5d_alive else False
        s5d_result = {
            "sighups_sent": sighups_sent,
            "client_responses": dict(hup_stats),
            "server_survived": s5d_alive,
            "post_healthz_200": s5d_health,
            "pass": s5d_alive and s5d_health and hup_stats["200"] > 0 and hup_stats["err"] == 0,
        }
        print(
            f"        sighups={sighups_sent} responses={dict(hup_stats)} survived={s5d_alive}",
            flush=True,
        )
    finally:
        if p_hup.poll() is None:
            p_hup.terminate()
            p_hup.wait(timeout=5)
        s5d_log.close()

    return {
        "scenario": "S5_chaos_and_failure_injection",
        "S5a_sigkill_crash": {
            "cycles": 3,
            "accepted_before_kill": s5a_accepted,
            "persisted_after_restart": s5a_persisted,
            "restarted_healthz_200": s5a_restarted,
            "forgestore_json_valid": s5a_json_ok,
            "integrity": s5a_integrity,
            "pass": s5a_pass,
        },
        "S5b_enospc_full_disk": s5b_result,
        "S5c_low_nofile_128": s5c_result,
        "S5d_live_sighup_storm": s5d_result,
        "pass": s5a_pass and s5b_result["pass"] and s5c_result["pass"] and s5d_result["pass"],
    }


# ---------------------------------------------------------------------------
# S4: Large Monorepo & Pack/xdiff Memory/CPU Cap Stress (2.5k quick / 10k overload)
# ---------------------------------------------------------------------------
def _populate_monorepo_tree(repo_dir: pathlib.Path, n_dirs: int, n_per_dir: int) -> None:
    repo_dir.mkdir(parents=True, exist_ok=True)
    for d in range(n_dirs):
        sub = repo_dir / f"pkg_{d:02d}"
        sub.mkdir(parents=True, exist_ok=True)
        for f in range(n_per_dir):
            body = (
                f"// Package {d:02d} module {f:02d}\n"
                f"pub fn compute_{d}_{f}(x: u64) -> u64 {{ x.wrapping_mul({d * 131 + f + 1}) ^ 0x9e3779b9 }}\n"
                f"pub const TAG_{d}_{f}: &str = \"monorepo-pkg-{d:02d}-mod-{f:02d}-v1\";\n"
            )
            (sub / f"mod_{f:02d}.rs").write_text(body, encoding="utf-8")
    # Heavy 4,000-line file for xdiff stress
    big_lines = [
        f"pub fn line_item_{i:04d}(v: i64) -> i64 {{ v.wrapping_add({i * 7 + 3}) }}\n"
        for i in range(4000)
    ]
    (repo_dir / "big_module.rs").write_text("".join(big_lines), encoding="utf-8")
    # Deterministic 2 MiB incompressible binary blob for pack stress
    rng = random.Random(20261129)
    (repo_dir / "binary_asset.bin").write_bytes(rng.randbytes(2 * 1024 * 1024))


def _mutate_monorepo_tree(repo_dir: pathlib.Path, n_dirs: int) -> int:
    modified = 0
    for d in range(n_dirs):
        sub = repo_dir / f"pkg_{d:02d}"
        for f in (0, 1):
            p = sub / f"mod_{f:02d}.rs"
            p.write_text(
                p.read_text(encoding="utf-8") + f"// mutated wave 1 dir={d} mod={f}\n",
                encoding="utf-8",
            )
            modified += 1
    # Mutate 40 scattered hunks across the 4,000-line xdiff target
    big_path = repo_dir / "big_module.rs"
    lines = big_path.read_text(encoding="utf-8").splitlines(keepends=True)
    for idx in range(50, 4000, 100):
        lines[idx] = f"pub fn line_item_{idx:04d}(v: i64) -> i64 {{ v.wrapping_mul({idx + 11}) }} // edited\n"
    big_path.write_text("".join(lines), encoding="utf-8")
    modified += 1
    return modified


def _run_monorepo_tool(
    tool_name: str,
    bin_path: str,
    repo_dir: pathlib.Path,
    clone_dir: pathlib.Path,
    n_dirs: int,
    n_per_dir: int,
) -> dict:
    _populate_monorepo_tree(repo_dir, n_dirs, n_per_dir)
    ops: dict[str, dict] = {}
    all_rc_zero = True

    def rec(op_name: str, cmd: list[str], cwd: pathlib.Path | None) -> tuple[int, str, str]:
        nonlocal all_rc_zero
        rc, out, err, wall_ms, rss_kb = run_cmd_measured(cmd, cwd=cwd, timeout=300.0)
        if rc != 0:
            all_rc_zero = False
        ops[op_name] = {
            "rc": rc,
            "wall_ms": wall_ms,
            "max_rss_kb": rss_kb,
            "stdout_bytes": len(out.encode("utf-8")),
            "stderr_tail": err.strip()[-200:] if rc != 0 else "",
        }
        return rc, out, err

    rec("init", [bin_path, "init", "-q", "-b", "main"], repo_dir)
    rec("add_initial", [bin_path, "add", "."], repo_dir)
    rec("commit_initial", [bin_path, "commit", "-q", "-m", "monorepo seed"], repo_dir)
    _, st_clean_out, _ = rec("status_clean", [bin_path, "status", "--porcelain"], repo_dir)
    clean_lines = [ln for ln in st_clean_out.splitlines() if ln.strip()]

    expected_dirty = _mutate_monorepo_tree(repo_dir, n_dirs)
    _, st_dirty_out, _ = rec("status_dirty", [bin_path, "status", "--porcelain"], repo_dir)
    dirty_lines = [ln for ln in st_dirty_out.splitlines() if ln.strip()]

    rec("diff_stat", [bin_path, "diff", "--stat"], repo_dir)
    _, diff_full_out, _ = rec("diff_full", [bin_path, "diff"], repo_dir)
    rec("add_incremental", [bin_path, "add", "-A"], repo_dir)
    rec("commit_incremental", [bin_path, "commit", "-q", "-m", "monorepo wave 1 update"], repo_dir)

    # Create 3 additional history commits for multi-commit repack exercise
    for step in range(3):
        for d in range(min(25, n_dirs)):
            p = repo_dir / f"pkg_{d:02d}" / f"mod_{(step + 2) % n_per_dir:02d}.rs"
            p.write_text(p.read_text(encoding="utf-8") + f"// history step {step}\n", encoding="utf-8")
        rc_a, _, _ = run_cmd([bin_path, "add", "-A"], cwd=repo_dir, timeout=180.0)
        rc_c, _, _ = run_cmd([bin_path, "commit", "-q", "-m", f"history step {step}"], cwd=repo_dir, timeout=180.0)
        if rc_a != 0 or rc_c != 0:
            all_rc_zero = False

    rec("repack", [bin_path, "repack", "-adq"], repo_dir)
    rec("clone_bare", [bin_path, "clone", "-q", "--bare", str(repo_dir), str(clone_dir)], None)

    peak_rss_kb = max((v["max_rss_kb"] for v in ops.values()), default=0)
    print(
        f"  [S4] tool={tool_name} files={n_dirs * n_per_dir + 2} all_ok={all_rc_zero} "
        f"add={ops['add_initial']['wall_ms']}ms status_clean={ops['status_clean']['wall_ms']}ms "
        f"diff={ops['diff_full']['wall_ms']}ms repack={ops['repack']['wall_ms']}ms "
        f"clone={ops['clone_bare']['wall_ms']}ms peak_rss={peak_rss_kb}kB",
        flush=True,
    )
    return {
        "tool": tool_name,
        "all_rc_zero": all_rc_zero,
        "clean_status_lines": len(clean_lines),
        "dirty_status_lines": len(dirty_lines),
        "expected_dirty_lines": expected_dirty,
        "diff_bytes": len(diff_full_out.encode("utf-8")),
        "peak_rss_kb": peak_rss_kb,
        "ops": ops,
    }


def run_s4_monorepo_stress(
    profile: str,
    arks_bin: str,
    git_bin: str,
    tmp_root: pathlib.Path,
) -> dict:
    n_dirs, n_per_dir = (50, 50) if profile == "quick" else (100, 100)
    total_files = n_dirs * n_per_dir + 2
    s4_dir = tmp_root / "s4-monorepo"
    s4_dir.mkdir(parents=True, exist_ok=True)
    print(f"  [S4] running {total_files}-file monorepo stress (stock git vs arks) ...", flush=True)

    git_repo = s4_dir / "repo-git"
    git_clone = s4_dir / "clone-git.git"
    arks_repo = s4_dir / "repo-arks"
    arks_clone = s4_dir / "clone-arks.git"

    git_res = _run_monorepo_tool("stock_git", git_bin, git_repo, git_clone, n_dirs, n_per_dir)
    # Free stock git worktree immediately to keep disk/tmp footprint tight under cgroups
    shutil.rmtree(git_repo, ignore_errors=True)
    shutil.rmtree(git_clone, ignore_errors=True)

    arks_res = _run_monorepo_tool("arks", arks_bin, arks_repo, arks_clone, n_dirs, n_per_dir)
    repo_integrity = check_repo_integrity(git_bin, arks_repo / ".git")
    clone_integrity = check_repo_integrity(git_bin, arks_clone)

    rss_limit_kb = 512 * 1024  # 512 MiB peak child RSS ceiling
    invariants = {
        "all_arks_ops_exit_zero": arks_res["all_rc_zero"],
        "status_clean_parity": arks_res["clean_status_lines"] == 0
        and arks_res["clean_status_lines"] == git_res["clean_status_lines"],
        "status_dirty_parity": arks_res["dirty_status_lines"] == arks_res["expected_dirty_lines"]
        and arks_res["dirty_status_lines"] == git_res["dirty_status_lines"],
        "diff_non_empty": arks_res["diff_bytes"] > 0,
        "peak_rss_under_512m": arks_res["peak_rss_kb"] < rss_limit_kb,
        "repo_git_fsck_ok": repo_integrity["fsck_ok"],
        "clone_git_fsck_ok": clone_integrity["fsck_ok"],
        "zero_orphan_files": (
            repo_integrity["orphan_locks"]
            + repo_integrity["orphan_tmps"]
            + clone_integrity["orphan_locks"]
            + clone_integrity["orphan_tmps"]
        )
        == 0,
    }
    return {
        "scenario": "S4_large_monorepo_pack_xdiff",
        "total_files": total_files,
        "rss_limit_kb": rss_limit_kb,
        "stock_git": git_res,
        "arks": arks_res,
        "repo_integrity": repo_integrity,
        "clone_integrity": clone_integrity,
        "invariants": invariants,
        "pass": all(invariants.values()),
    }


# ---------------------------------------------------------------------------
# S6: Long-Running Endurance Soak (RSS / FD / p95 Drift & Leak Audit)
# ---------------------------------------------------------------------------
def run_s6_endurance_soak(
    profile: str,
    soak_minutes: float,
    arks_bin: str,
    git_bin: str,
    tmp_root: pathlib.Path,
    telemetry_sink: list[dict],
) -> dict:
    soak_secs = max(int(round(soak_minutes * 60.0)), 20)
    s6_dir = tmp_root / "s6-soak"
    seed = s6_dir / "seed"
    bare = s6_dir / "repo.git"
    seed_repo(arks_bin, seed, bare_path=bare)

    ssh_host = s6_dir / "host_ed25519"
    ssh_client = s6_dir / "client_ed25519"
    auth_keys = s6_dir / "authorized_keys"
    run_cmd(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(ssh_host)])
    run_cmd(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(ssh_client)])
    shutil.copyfile(f"{ssh_client}.pub", auth_keys)

    http_port = find_free_port()
    ssh_port = find_free_port()

    # Prepare a single local push clone reused sequentially by the push soak worker
    push_clone = s6_dir / "push-clone"
    rc_cl, _, err_cl = run_cmd([arks_bin, "clone", "-q", str(bare), str(push_clone)])
    if rc_cl != 0:
        raise RuntimeError(f"S6 prepare push clone failed: {err_cl}")
    run_cmd(
        [arks_bin, "remote", "set-url", "origin", f"http://127.0.0.1:{http_port}/repo.git"],
        cwd=push_clone,
    )

    srv_env = dict(os.environ)
    srv_env["ARKS_HTTP_MAX_CONCURRENCY"] = "128"
    srv_env["ARKS_HTTP_HEADER_TIMEOUT_SECS"] = "10"
    srv_log = (s6_dir / "serve.log").open("w", encoding="utf-8")
    proc = subprocess.Popen(
        [
            arks_bin,
            "serve",
            "--no-forge",
            "--listen",
            f"127.0.0.1:{http_port}",
            "--ssh-listen",
            f"127.0.0.1:{ssh_port}",
            "--ssh-host-key",
            str(ssh_host),
            "--authorized-keys",
            str(auth_keys),
            str(bare),
        ],
        env=srv_env,
        stdout=srv_log,
        stderr=subprocess.STDOUT,
    )

    try:
        if not wait_healthz(http_port):
            raise RuntimeError("S6: arks serve failed to become healthy")
        st_seed = http_form_post(http_port, "/issues", "title=SoakSeed&body=base")
        if st_seed != 303:
            raise RuntimeError(f"S6: seed issue failed ({st_seed})")

        s6_samples: list[dict] = []
        sampler = TelemetrySampler(proc.pid, "S6", s6_samples, interval=10.0)
        sampler.start()

        stop_ev = threading.Event()
        lock = threading.Lock()
        http_status = collections.Counter()
        json_corrupt = 0
        forge_issues_303 = 0
        forge_comments_303 = 0
        forge_err = 0
        push_ok = 0
        push_err = 0
        lfs_ok = 0
        lfs_err = 0
        ssh_ok = 0
        ssh_err = 0
        sighups_sent = 0
        lat_q1_ms: list[float] = []
        lat_q4_ms: list[float] = []

        t_start = time.monotonic()
        q1_end = t_start + soak_secs * 0.25
        q4_start = t_start + soak_secs * 0.75

        read_paths = (
            "/info/refs?service=git-upload-pack",
            "/api/v1/issues",
            "/healthz",
            "/metrics",
            "/",
        )

        def reader_pool_worker(idx: int) -> None:
            nonlocal json_corrupt
            conn = http.client.HTTPConnection("127.0.0.1", http_port, timeout=10.0)
            step = idx
            try:
                while not stop_ev.is_set():
                    path = read_paths[step % len(read_paths)]
                    step += 1
                    t0 = time.monotonic()
                    try:
                        conn.request("GET", path, headers={"Connection": "keep-alive"})
                        r = conn.getresponse()
                        body = r.read()
                        dt_ms = (time.monotonic() - t0) * 1000.0
                        now_m = time.monotonic()
                        bad_json = False
                        if r.status == 200 and path == "/api/v1/issues":
                            try:
                                json.loads(body.decode("utf-8"))
                            except Exception:
                                bad_json = True
                        with lock:
                            http_status[str(r.status)] += 1
                            if bad_json:
                                json_corrupt += 1
                            if now_m <= q1_end and len(lat_q1_ms) < 20000:
                                lat_q1_ms.append(dt_ms)
                            elif now_m >= q4_start and len(lat_q4_ms) < 20000:
                                lat_q4_ms.append(dt_ms)
                        if r.status in (408, 413, 503):
                            conn.close()
                            conn = http.client.HTTPConnection("127.0.0.1", http_port, timeout=10.0)
                    except Exception:
                        with lock:
                            http_status["conn_err"] += 1
                        conn.close()
                        conn = http.client.HTTPConnection("127.0.0.1", http_port, timeout=10.0)
                    stop_ev.wait(0.05)
            finally:
                conn.close()

        def forge_writer_worker(idx: int) -> None:
            nonlocal forge_issues_303, forge_comments_303, forge_err
            n = 0
            while not stop_ev.is_set():
                if (n + idx) % 2 == 0:
                    st = http_form_post(http_port, "/issues", f"title=SoakW{idx}N{n}&body=soak", timeout=15.0)
                    with lock:
                        if st == 303:
                            forge_issues_303 += 1
                        else:
                            forge_err += 1
                else:
                    st = http_form_post(http_port, "/issues/1/comment", f"body=SoakCommentW{idx}N{n}", timeout=15.0)
                    with lock:
                        if st == 303:
                            forge_comments_303 += 1
                        else:
                            forge_err += 1
                n += 1
                stop_ev.wait(0.45)

        def push_and_lfs_worker() -> None:
            nonlocal push_ok, push_err, lfs_ok, lfs_err
            n = 0
            while not stop_ev.is_set():
                # Smart-HTTP push on rotating branch
                br = f"soak-branch-{n % 8}"
                run_cmd([arks_bin, "checkout", "-q", "-B", br, "main"], cwd=push_clone)
                (push_clone / "soak.txt").write_text(f"soak push {n}\n", encoding="utf-8")
                run_cmd([arks_bin, "add", "soak.txt"], cwd=push_clone)
                run_cmd([arks_bin, "commit", "-q", "-m", f"soak commit {n}"], cwd=push_clone)
                rc_p, _, _ = run_cmd(
                    [arks_bin, "push", "-q", "--force", "origin", br], cwd=push_clone, timeout=30.0
                )
                with lock:
                    if rc_p == 0:
                        push_ok += 1
                    else:
                        push_err += 1

                # LFS 256 KiB batch + PUT + GET SHA-256 verification
                blob = f"SOAK-LFS-{n % 16}-".encode() * 16384
                oid = hashlib.sha256(blob).hexdigest()
                conn = http.client.HTTPConnection("127.0.0.1", http_port, timeout=15.0)
                try:
                    batch = json.dumps(
                        {"operation": "upload", "transfers": ["basic"], "objects": [{"oid": oid, "size": len(blob)}]}
                    ).encode("utf-8")
                    conn.request(
                        "POST",
                        "/info/lfs/objects/batch",
                        body=batch,
                        headers={
                            "Content-Type": "application/vnd.git-lfs+json",
                            "Accept": "application/vnd.git-lfs+json",
                        },
                    )
                    r1 = conn.getresponse()
                    r1.read()
                    conn.request("PUT", f"/info/lfs/objects/{oid}", body=blob)
                    r2 = conn.getresponse()
                    r2.read()
                    conn.request("GET", f"/info/lfs/objects/{oid}")
                    r3 = conn.getresponse()
                    got = r3.read()
                    ok_lfs = (
                        r1.status == 200
                        and r2.status in (200, 201)
                        and r3.status == 200
                        and hashlib.sha256(got).hexdigest() == oid
                    )
                    with lock:
                        if ok_lfs:
                            lfs_ok += 1
                        else:
                            lfs_err += 1
                except Exception:
                    with lock:
                        lfs_err += 1
                finally:
                    conn.close()
                n += 1
                stop_ev.wait(1.5)

        def ssh_worker() -> None:
            nonlocal ssh_ok, ssh_err
            ssh_cmd = (
                f"ssh -i {ssh_client} -o StrictHostKeyChecking=no "
                f"-o UserKnownHostsFile=/dev/null -o IdentitiesOnly=yes "
                f"-o ConnectTimeout=5 -p {ssh_port}"
            )
            while not stop_ev.is_set():
                rc_s, out_s, _ = run_cmd(
                    [git_bin, "ls-remote", f"ssh://git@127.0.0.1:{ssh_port}/repo.git"],
                    env={"GIT_SSH_COMMAND": ssh_cmd},
                    timeout=15.0,
                )
                with lock:
                    if rc_s == 0 and "HEAD" in out_s:
                        ssh_ok += 1
                    else:
                        ssh_err += 1
                stop_ev.wait(2.0)

        print(
            f"  [S6] starting endurance soak for {soak_secs}s ({soak_minutes:.1f} min) "
            f"with 8 readers + 2 Forge writers + Push/LFS + SSH + SIGHUP/30s ...",
            flush=True,
        )
        threads = [threading.Thread(target=reader_pool_worker, args=(i,), daemon=True) for i in range(8)]
        threads.extend(threading.Thread(target=forge_writer_worker, args=(i,), daemon=True) for i in range(2))
        threads.append(threading.Thread(target=push_and_lfs_worker, daemon=True))
        threads.append(threading.Thread(target=ssh_worker, daemon=True))
        for t in threads:
            t.start()

        deadline = t_start + soak_secs
        next_sighup = t_start + 30.0
        next_log = t_start + 60.0
        while time.monotonic() < deadline and proc.poll() is None:
            now_m = time.monotonic()
            if now_m >= next_sighup:
                proc.send_signal(signal.SIGHUP)
                sighups_sent += 1
                next_sighup += 30.0
            if now_m >= next_log:
                rss_now, fds_now, thr_now = read_proc_metrics(proc.pid)
                elapsed = int(now_m - t_start)
                print(
                    f"       [S6 @{elapsed}s/{soak_secs}s] rss={rss_now}kB fds={fds_now} thr={thr_now} "
                    f"http200={http_status['200']} forge_w={forge_issues_303 + forge_comments_303} "
                    f"push={push_ok} lfs={lfs_ok} ssh={ssh_ok} sighup={sighups_sent}",
                    flush=True,
                )
                next_log += 60.0
            time.sleep(0.5)

        stop_ev.set()
        for t in threads:
            t.join(timeout=15.0)
        actual_secs = round(time.monotonic() - t_start, 2)

        # Verify zero lost updates against persisted ForgeStore
        conn = http.client.HTTPConnection("127.0.0.1", http_port, timeout=15.0)
        conn.request("GET", "/api/v1/issues")
        ri = conn.getresponse()
        issues_data = json.loads(ri.read().decode("utf-8"))
        conn.close()
        persisted_issues = len(issues_data)
        seed_issue = next((x for x in issues_data if x.get("id") == 1), {})
        persisted_comments = len(seed_issue.get("comments", []))
        lost_updates = max((1 + forge_issues_303) - persisted_issues, 0) + max(
            forge_comments_303 - persisted_comments, 0
        )

        # Wait > KEEP_ALIVE_IDLE_SECS for full idle drain
        time.sleep(6.5)
        alive = proc.poll() is None
        post_health = wait_healthz(http_port, timeout=5.0) if alive else False
        telemetry = sampler.stop()
        telemetry_sink.extend(s6_samples)
        integrity = check_repo_integrity(git_bin, bare)

        # Analyze post-warmup RSS plateau (Q2 vs Q4)
        rss_vals = [int(r["rss_kb"]) for r in s6_samples if int(r["rss_kb"]) > 0]
        if len(rss_vals) >= 4:
            q_len = max(len(rss_vals) // 4, 1)
            rss_q2_med_kb = round(statistics.median(rss_vals[q_len : 2 * q_len]), 1)
            rss_q4_med_kb = round(statistics.median(rss_vals[-q_len:]), 1)
        elif rss_vals:
            rss_q2_med_kb = float(rss_vals[0])
            rss_q4_med_kb = float(rss_vals[-1])
        else:
            rss_q2_med_kb = float(telemetry["rss_before_kb"])
            rss_q4_med_kb = float(telemetry["rss_after_kb"])
        rss_growth_kb = round(max(rss_q4_med_kb - rss_q2_med_kb, 0.0), 1)

        n_5xx_unexpected = sum(v for k, v in http_status.items() if k.startswith("5") and k != "503")
        invariants = {
            "server_survived": alive,
            "post_soak_healthz_200": post_health,
            "zero_unexpected_5xx": n_5xx_unexpected == 0,
            "zero_corrupt_reads": json_corrupt == 0 and lfs_err == 0,
            "zero_lost_updates": lost_updates == 0,
            "fd_delta_bounded": telemetry["fd_delta"] <= 4,
            "rss_plateau_bounded": rss_growth_kb <= 64 * 1024,
            "git_fsck_ok": integrity["fsck_ok"],
            "zero_orphan_files": integrity["orphan_locks"] == 0 and integrity["orphan_tmps"] == 0,
        }
        p95_q1 = percentile(lat_q1_ms, 95)
        p95_q4 = percentile(lat_q4_ms, 95)
        print(
            f"  [S6] done ({actual_secs}s): http={dict(http_status)} forge={forge_issues_303}+{forge_comments_303} "
            f"(lost={lost_updates}) push={push_ok}/{push_ok + push_err} lfs={lfs_ok}/{lfs_ok + lfs_err} "
            f"ssh={ssh_ok}/{ssh_ok + ssh_err} sighup={sighups_sent} rss_growth={rss_growth_kb}kB "
            f"fd_delta={telemetry['fd_delta']} p95_q1={p95_q1}ms p95_q4={p95_q4}ms pass={all(invariants.values())}",
            flush=True,
        )
        return {
            "scenario": "S6_endurance_soak",
            "duration_secs": actual_secs,
            "soak_minutes_target": soak_minutes,
            "http_status": dict(http_status),
            "json_corrupt": json_corrupt,
            "forge": {
                "issues_accepted": forge_issues_303,
                "comments_accepted": forge_comments_303,
                "persisted_issues": persisted_issues,
                "persisted_comments": persisted_comments,
                "write_errors": forge_err,
                "lost_updates": lost_updates,
            },
            "push": {"ok": push_ok, "err": push_err},
            "lfs": {"ok_verified": lfs_ok, "err": lfs_err},
            "ssh": {"ok": ssh_ok, "err": ssh_err},
            "sighups_sent": sighups_sent,
            "latency_drift": {
                "p95_q1_ms": p95_q1,
                "p95_q4_ms": p95_q4,
            },
            "rss_drift": {
                "samples": len(rss_vals),
                "rss_q2_median_kb": rss_q2_med_kb,
                "rss_q4_median_kb": rss_q4_med_kb,
                "rss_growth_kb": rss_growth_kb,
            },
            "telemetry": telemetry,
            "integrity": integrity,
            "invariants": invariants,
            "pass": all(invariants.values()),
        }
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        srv_log.close()


def render_markdown(receipt: dict) -> str:
    env = receipt["environment"]
    lines = [
        f"# arks Overload Stress & Chaos Report (`{receipt['profile']}`)",
        "",
        f"- **Generated (UTC):** `{receipt['timestamp_utc']}`",
        f"- **arks binary:** `{env['arks_version']}`",
        f"- **Stock Git oracle:** `{env['stock_git']}`",
        f"- **Venue:** `in_docker={env['in_docker']}`, `cpus={env['cpus']}`, `cgroup_mem={env['cgroup_memory']}`, `nofile={env['nofile_limit']}`",
        f"- **Overall survival invariants:** **{'PASS' if receipt['overall_pass'] else 'FINDINGS_DETECTED'}**",
        "",
    ]

    if "S1" in receipt["scenarios"]:
        s1 = receipt["scenarios"]["S1"]
        lines.extend(
            [
                f"## S1 — Multi-Agent Local `.git` Contention Storm (**{'PASS' if s1['pass'] else 'FAIL'}**)",
                "",
                "| Workers | Mode | Succeeded | Success % | Lock Errs | Ref CAS | Commits/s | p50 (ms) | p95 (ms) | p99 (ms) | `git fsck` | Orphans |",
                "|--------:|------|----------:|----------:|----------:|--------:|----------:|---------:|---------:|---------:|------------|--------:|",
            ]
        )
        for w in s1["waves"]:
            orph = w["integrity"]["orphan_locks"] + w["integrity"]["orphan_tmps"]
            lines.append(
                f"| {w['workers']} | `{w['mode']}` | {w['succeeded']}/{w['workers']} | "
                f"{w['success_rate_pct']}% | {w['lock_errors']} | {w.get('ref_cas_errors', 0)} | {w['commits_per_sec']} | "
                f"{w['p50_ms']} | {w['p95_ms']} | {w['p99_ms']} | "
                f"{'OK' if w['integrity']['fsck_ok'] else 'FAIL'} | {orph} |"
            )
        lines.append("")

    if "S2" in receipt["scenarios"]:
        s2 = receipt["scenarios"]["S2"]
        t = s2["telemetry"]
        lines.extend(
            [
                f"## S2 — `arks serve` Connection Saturation, Slowloris & 413 Bombs (**{'PASS' if s2['pass'] else 'FAIL'}**)",
                "",
                f"- **Config:** cap=`{s2['config']['max_concurrency_cap']}`, flood=`{s2['config']['flood_clients']}×{s2['config']['reqs_per_client']}`, slowloris=`{s2['config']['slowloris_clients']}`, bombs=`{s2['config']['bomb_clients']}`",
                f"- **Status counts:** `{s2['status_counts']}` (503 with `Retry-After`: `{s2['retry_after_503_count']}`)",
                f"- **Slowloris:** `{s2['slowloris']}` | **Bombs:** `{s2['bombs']}`",
                f"- **Latency:** p50=`{s2['p50_ms']}ms`, p95=`{s2['p95_ms']}ms`, p99=`{s2['p99_ms']}ms`",
                f"- **Telemetry:** `fd_before={t['fd_before']}`, `fd_peak={t['fd_peak']}`, `fd_after={t['fd_after']}` (`fd_delta={t['fd_delta']}`), `rss_peak={t['rss_peak_kb']} kB`, `threads_peak={t['threads_peak']}`",
                f"- **Invariants:** `{s2['invariants']}`",
                "",
            ]
        )

    if "S3" in receipt["scenarios"]:
        s3 = receipt["scenarios"]["S3"]
        fw = s3["forge_writes"]
        t = s3["telemetry"]
        lines.extend(
            [
                f"## S3 — All-in-One Forge Mixed Write Storm (**{'PASS' if s3['pass'] else 'FAIL'}**)",
                "",
                f"- **Forge writers ({fw['target_per_type'] * 3} concurrent):** issues=`{fw['issues']}`, comments=`{fw['comments']}`, releases=`{fw['releases']}` | **Lost updates:** `{fw['total_lost_updates']}` | p95=`{fw['p95_ms']}ms`, p99=`{fw['p99_ms']}ms`",
                f"- **Smart-HTTP push:** `{s3['push']}` (missing disjoint branches: `{len(s3['missing_pushed_branches'])}`)",
                f"- **LFS PUT/GET:** `{s3['lfs']}` | **SSH `ls-remote`:** `{s3['ssh']}` | **Readers:** `{s3['readers']}`",
                f"- **Telemetry:** `fd_delta={t['fd_delta']}`, `fd_peak={t['fd_peak']}`, `rss_peak={t['rss_peak_kb']} kB`, `threads_peak={t['threads_peak']}`",
                f"- **Invariants:** `{s3['invariants']}`",
                "",
            ]
        )

    if "S4" in receipt["scenarios"]:
        s4 = receipt["scenarios"]["S4"]
        g_ops = s4["stock_git"]["ops"]
        a_ops = s4["arks"]["ops"]
        lines.extend(
            [
                f"## S4 — Large Monorepo ({s4['total_files']} files) & Pack/`xdiff` Cap Stress (**{'PASS' if s4['pass'] else 'FAIL'}**)",
                "",
                "| Operation | Stock Git (ms) | Stock Git RSS (kB) | `arks` (ms) | `arks` RSS (kB) | Ratio (`arks`/`git`) |",
                "|---|---:|---:|---:|---:|---:|",
            ]
        )
        for op_key in (
            "add_initial",
            "commit_initial",
            "status_clean",
            "status_dirty",
            "diff_stat",
            "diff_full",
            "add_incremental",
            "commit_incremental",
            "repack",
            "clone_bare",
        ):
            gm = g_ops[op_key]["wall_ms"]
            am = a_ops[op_key]["wall_ms"]
            ratio = round(am / gm, 2) if gm > 0 else 0.0
            lines.append(
                f"| `{op_key}` | {gm} | {g_ops[op_key]['max_rss_kb']} | {am} | {a_ops[op_key]['max_rss_kb']} | {ratio}× |"
            )
        lines.extend(
            [
                "",
                f"- **Peak child RSS:** `arks={s4['arks']['peak_rss_kb']} kB` (limit `< {s4['rss_limit_kb']} kB`) | `stock_git={s4['stock_git']['peak_rss_kb']} kB`",
                f"- **Invariants:** `{s4['invariants']}`",
                "",
            ]
        )

    if "S5" in receipt["scenarios"]:
        s5 = receipt["scenarios"]["S5"]
        lines.extend(
            [
                f"## S5 — Chaos & Failure Injection (**{'PASS' if s5['pass'] else 'FAIL'}**)",
                "",
                f"- **S5a (`SIGKILL` ×3 mid-storm):** pass=`{s5['S5a_sigkill_crash']['pass']}`, persisted=`{s5['S5a_sigkill_crash']['persisted_after_restart']}`, json_valid=`{s5['S5a_sigkill_crash']['forgestore_json_valid']}`, fsck=`{s5['S5a_sigkill_crash']['integrity']['fsck_ok']}`, orphan_tmps=`{s5['S5a_sigkill_crash']['integrity']['orphan_tmps']}`",
                f"- **S5b (`ENOSPC` disk-full):** `{s5['S5b_enospc_full_disk']}`",
                f"- **S5c (`RLIMIT_NOFILE=128`):** `{s5['S5c_low_nofile_128']}`",
                f"- **S5d (Live `SIGHUP` storm):** `{s5['S5d_live_sighup_storm']}`",
                "",
            ]
        )

    if "S6" in receipt["scenarios"]:
        s6 = receipt["scenarios"]["S6"]
        t = s6["telemetry"]
        rd = s6["rss_drift"]
        ld = s6["latency_drift"]
        lines.extend(
            [
                f"## S6 — Long-Running Endurance Soak ({s6['duration_secs']}s) (**{'PASS' if s6['pass'] else 'FAIL'}**)",
                "",
                f"- **HTTP status:** `{s6['http_status']}` | **JSON corrupt:** `{s6['json_corrupt']}` | **SIGHUP reloads:** `{s6['sighups_sent']}`",
                f"- **Forge writes:** `{s6['forge']}` | **Push:** `{s6['push']}` | **LFS:** `{s6['lfs']}` | **SSH:** `{s6['ssh']}`",
                f"- **Latency drift:** `p95_q1={ld['p95_q1_ms']}ms` → `p95_q4={ld['p95_q4_ms']}ms`",
                f"- **RSS plateau:** `q2_med={rd['rss_q2_median_kb']} kB` → `q4_med={rd['rss_q4_median_kb']} kB` (`growth={rd['rss_growth_kb']} kB`, `rss_peak={t['rss_peak_kb']} kB`)",
                f"- **Telemetry:** `fd_before={t['fd_before']}`, `fd_peak={t['fd_peak']}`, `fd_after={t['fd_after']}` (`fd_delta={t['fd_delta']}`), `threads_peak={t['threads_peak']}`",
                f"- **Invariants:** `{s6['invariants']}`",
                "",
            ]
        )

    return "\n".join(lines)


def read_cgroup_mem_limit() -> str:
    for p in ("/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes"):
        path = pathlib.Path(p)
        if path.is_file():
            return path.read_text(encoding="utf-8").strip()
    return "unknown"


def main() -> int:
    parser = argparse.ArgumentParser(description="Run arks overload stress & chaos suite")
    parser.add_argument("--profile", choices=["quick", "overload", "endurance"], default="overload")
    parser.add_argument("--scenarios", default="s1,s2,s3,s4,s5,s6", help="Comma-separated: s1,s2,s3,s4,s5,s6")
    parser.add_argument(
        "--soak-minutes",
        type=float,
        default=None,
        help="S6 endurance soak duration in minutes (default: 1 quick, 5 overload, 30 endurance)",
    )
    parser.add_argument("--out-dir", type=pathlib.Path, required=True)
    parser.add_argument("--arks-bin", default=shutil.which("arks") or "/usr/local/bin/arks")
    parser.add_argument("--git-bin", default=shutil.which("git") or "/usr/bin/git")
    parser.add_argument("--enospc-dir", type=pathlib.Path, default=None)
    args = parser.parse_args()

    soak_minutes = args.soak_minutes
    if soak_minutes is None:
        soak_minutes = {"quick": 1.0, "overload": 5.0, "endurance": 30.0}[args.profile]

    selected = {s.strip().lower() for s in args.scenarios.split(",") if s.strip()}
    _, arks_ver, _ = run_cmd([args.arks_bin, "--version"])
    _, git_ver, _ = run_cmd([args.git_bin, "--version"])
    nofile_soft, nofile_hard = resource.getrlimit(resource.RLIMIT_NOFILE)

    print(f"=== arks Stress & Chaos Suite (profile={args.profile}, scenarios={sorted(selected)}) ===", flush=True)
    print(f"  arks: {arks_ver.strip()} | stock_git: {git_ver.strip()}", flush=True)

    telemetry_rows: list[dict] = []
    scenarios_out: dict = {}
    tmp_root = pathlib.Path(tempfile.mkdtemp(prefix="arks-stress-work-"))
    try:
        if "s1" in selected:
            scenarios_out["S1"] = run_s1_local_contention(args.profile, args.arks_bin, args.git_bin, tmp_root)
        if "s2" in selected:
            scenarios_out["S2"] = run_s2_http_saturation(
                args.profile, args.arks_bin, args.git_bin, tmp_root, telemetry_rows
            )
        if "s3" in selected:
            scenarios_out["S3"] = run_s3_allinone_forge_storm(
                args.profile, args.arks_bin, args.git_bin, tmp_root, telemetry_rows
            )
        if "s4" in selected:
            scenarios_out["S4"] = run_s4_monorepo_stress(args.profile, args.arks_bin, args.git_bin, tmp_root)
        if "s5" in selected:
            scenarios_out["S5"] = run_s5_chaos(args.arks_bin, args.git_bin, tmp_root, args.enospc_dir)
        if "s6" in selected:
            scenarios_out["S6"] = run_s6_endurance_soak(
                args.profile, soak_minutes, args.arks_bin, args.git_bin, tmp_root, telemetry_rows
            )
    finally:
        shutil.rmtree(tmp_root, ignore_errors=True)

    overall_pass = all(v.get("pass", False) for v in scenarios_out.values())
    receipt = {
        "schema": "arks-stress-receipt/v1",
        "spec": ".spec/sot/stress-overload-verification.sot.md",
        "timestamp_utc": now_utc(),
        "profile": args.profile,
        "environment": {
            "in_docker": pathlib.Path("/.dockerenv").exists(),
            "arks_version": arks_ver.strip(),
            "stock_git": git_ver.strip(),
            "cpus": os.cpu_count(),
            "cgroup_memory": read_cgroup_mem_limit(),
            "nofile_limit": f"{nofile_soft}:{nofile_hard}",
        },
        "scenarios": scenarios_out,
        "overall_pass": overall_pass,
    }

    args.out_dir.mkdir(parents=True, exist_ok=True)
    (args.out_dir / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    with (args.out_dir / "telemetry.csv").open("w", newline="", encoding="utf-8") as cf:
        writer = csv.DictWriter(cf, fieldnames=["ts_utc", "scenario", "rss_kb", "open_fds", "threads"])
        writer.writeheader()
        writer.writerows(telemetry_rows)
    md = render_markdown(receipt)
    (args.out_dir / "report.md").write_text(md, encoding="utf-8")

    print("\n" + md, flush=True)
    return 0 if overall_pass else 2


if __name__ == "__main__":
    raise SystemExit(main())
