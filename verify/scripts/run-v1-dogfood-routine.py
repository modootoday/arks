#!/usr/bin/env python3
"""v1.0 Dogfooding Maintenance Routine Harness (R1-R17 / D1-D4; Core + Packs A-E).

Executes real-world v1.0 repository maintenance workflows directly through `arks`
(`git`, `gh`, and `arks` personalities plus `arks lease`, `arks shim`, `arks doctor`)
on an isolated clone of the real `modootoday/arks` repository, compares behavior
against independent stock `git`/`gh` oracles (including `git fsck --full --strict`),
never silently falls back, and emits:
  - telemetry.jsonl    (one structured JSON object per invoked command)
  - summary.json       (machine-readable suite/severity rollups and R7 timings)
  - friction-ledger.md (ranked P0-P3 real-world defect & friction ledger)
  - venue-note.txt     (advisory host vs authoritative Docker clean-room venue)

Normative SoT: .spec/sot/v1-dogfooding-maintenance-routine.sot.md
"""
from __future__ import annotations

import argparse
import concurrent.futures
import datetime
import hashlib
import hmac
import json
import os
import pathlib
import platform
import re
import shutil
import socket
import statistics
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.error
import urllib.request
from typing import Any

OWNER_NAME = "Choi Won"
OWNER_EMAIL = "1237913+myso-kr@users.noreply.github.com"

TIME_BIN = shutil.which("time")
if TIME_BIN and not os.path.isfile("/usr/bin/time"):
    # Avoid shell builtin ambiguity; only use GNU time when present at /usr/bin/time.
    TIME_BIN = None
elif os.path.isfile("/usr/bin/time"):
    TIME_BIN = "/usr/bin/time"


def utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def wait_port(port: int, timeout_s: float = 10.0) -> bool:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return True
        except OSError:
            time.sleep(0.05)
    return False


def sanitize_text(text: str, replacements: list[tuple[str, str]]) -> str:
    out = text
    for needle, token in replacements:
        if needle:
            out = out.replace(needle, token)
    # Strip any remaining home paths so committed evidence passes HOME_PATH_RE.
    out = re.sub(r"/home/[a-zA-Z0-9._-]+/modootoday", "<workspace>", out)
    out = re.sub(r"/home/[a-zA-Z0-9._-]+", "<home>", out)
    out = re.sub(r"/Users/[a-zA-Z0-9._-]+", "<home>", out)
    # Redact bearer / basic tokens if any ever appear in diagnostics.
    out = re.sub(r"(?i)(authorization:\s*(?:bearer|basic)\s+)\S+", r"\1<redacted>", out)
    out = re.sub(r"\b(gh[pousr]_[A-Za-z0-9_]{10,}|github_pat_[A-Za-z0-9_]{10,})\b", "<redacted-token>", out)
    return out


class DogfoodRunner:
    def __init__(
        self,
        *,
        arks_bin: pathlib.Path,
        repo_root: pathlib.Path,
        out_dir: pathlib.Path,
        wave: str,
        venue: str,
        skip_github_probe: bool,
    ) -> None:
        self.arks_bin = arks_bin.resolve()
        self.repo_root = repo_root.resolve()
        self.out_dir = out_dir.resolve()
        self.wave = wave
        self.venue = venue
        self.skip_github_probe = skip_github_probe

        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.telemetry: list[dict[str, Any]] = []
        self.frictions: list[dict[str, Any]] = []
        self.suite_results: dict[str, dict[str, Any]] = {}
        self.r7_benchmarks: list[dict[str, Any]] = []
        self.fsck_checks: list[dict[str, Any]] = []
        self.tmp_root = pathlib.Path(tempfile.mkdtemp(prefix="arks-dogfood-"))
        self._replacements: list[tuple[str, str]] = [
            (str(self.tmp_root), "<tmp>"),
            (str(self.arks_bin), "<arks-bin>"),
            (str(self.repo_root), "<repo>"),
        ]
        self._friction_seq = 0
        self._bg_procs: list[subprocess.Popen[str]] = []

    def cleanup(self) -> None:
        for p in self._bg_procs:
            if p.poll() is None:
                try:
                    p.terminate()
                    p.wait(timeout=3)
                except Exception:
                    try:
                        p.kill()
                    except Exception:
                        pass
        shutil.rmtree(self.tmp_root, ignore_errors=True)

    def sanitize(self, text: str) -> str:
        return sanitize_text(text, self._replacements)

    def _next_friction_id(self, suite: str) -> str:
        self._friction_seq += 1
        return f"F-{suite}-{self._friction_seq:03d}"

    def record_friction(
        self,
        *,
        suite: str,
        level: str,
        severity: str,
        title: str,
        argv: list[str],
        detail: str,
        personality: str = "git",
    ) -> str:
        fid = self._next_friction_id(suite)
        self.frictions.append(
            {
                "id": fid,
                "suite": suite,
                "level": level,
                "severity": severity,
                "personality": personality,
                "title": self.sanitize(title),
                "argv": [self.sanitize(a) for a in argv],
                "detail": self.sanitize(detail)[:600],
            }
        )
        return fid

    def _exec_measured(
        self,
        cmd: list[str],
        *,
        cwd: pathlib.Path,
        env: dict[str, str] | None = None,
        timeout: int = 60,
        stdin_text: str | None = None,
    ) -> tuple[int, str, str, float, int | None]:
        run_env = os.environ.copy()
        if env:
            run_env.update(env)

        t0 = time.perf_counter()
        max_rss_kb: int | None = None
        if hasattr(os, "wait4") and stdin_text is None:
            out_file = self.tmp_root / f"stdout-{time.monotonic_ns()}.tmp"
            err_file = self.tmp_root / f"stderr-{time.monotonic_ns()}.tmp"
            try:
                with out_file.open("w+", encoding="utf-8") as fout, err_file.open(
                    "w+", encoding="utf-8"
                ) as ferr:
                    proc = subprocess.Popen(
                        cmd,
                        cwd=str(cwd),
                        env=run_env,
                        stdout=fout,
                        stderr=ferr,
                        stdin=subprocess.DEVNULL,
                    )
                    deadline = time.monotonic() + timeout
                    status = 0
                    rusage = None
                    while True:
                        pid, st, ru = os.wait4(proc.pid, os.WNOHANG)
                        if pid == proc.pid:
                            status = st
                            rusage = ru
                            break
                        if time.monotonic() >= deadline:
                            proc.kill()
                            _, st, ru = os.wait4(proc.pid, 0)
                            elapsed_ms = round((time.perf_counter() - t0) * 1000.0, 2)
                            fout.seek(0)
                            out = fout.read()
                            return 124, out, f"TIMEOUT after {timeout}s", elapsed_ms, None
                        time.sleep(0.002)
                    elapsed_ms = round((time.perf_counter() - t0) * 1000.0, 2)
                    rc = os.waitstatus_to_exitcode(status)
                    if rusage is not None and rusage.ru_maxrss > 0:
                        # Linux reports ru_maxrss in KiB; macOS reports bytes.
                        max_rss_kb = (
                            int(rusage.ru_maxrss // 1024)
                            if sys.platform == "darwin"
                            else int(rusage.ru_maxrss)
                        )
                    fout.seek(0)
                    ferr.seek(0)
                    out = fout.read()
                    err = ferr.read()
                    return rc, out, err, elapsed_ms, max_rss_kb
            finally:
                for tmpf in (out_file, err_file):
                    try:
                        tmpf.unlink()
                    except OSError:
                        pass

        try:
            proc = subprocess.run(
                cmd,
                cwd=str(cwd),
                env=run_env,
                input=stdin_text,
                text=True,
                capture_output=True,
                timeout=timeout,
            )
            rc = proc.returncode
            out = proc.stdout or ""
            err = proc.stderr or ""
        except subprocess.TimeoutExpired as exc:
            rc = 124
            out = (exc.stdout or "") if isinstance(exc.stdout, str) else ""
            err = f"TIMEOUT after {timeout}s"
        elapsed_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        return rc, out, err, elapsed_ms, max_rss_kb

    def run_arks(
        self,
        *,
        suite: str,
        level: str,
        personality: str,
        argv: list[str],
        cwd: pathlib.Path,
        env: dict[str, str] | None = None,
        expect_rc: int | None = 0,
        oracle_argv: list[str] | None = None,
        oracle_bin: str = "git",
        compare_stdout: bool = False,
        severity_on_fail: str = "P1",
        label: str = "",
        timeout: int = 60,
        stdin_text: str | None = None,
    ) -> dict[str, Any]:
        call_env = dict(env or {})
        if personality in ("git", "gh", "arks"):
            call_env["ARKS_PERSONALITY"] = personality
        rc, out, err, elapsed_ms, rss_kb = self._exec_measured(
            [str(self.arks_bin), *argv],
            cwd=cwd,
            env=call_env,
            timeout=timeout,
            stdin_text=stdin_text,
        )

        oracle_rc: int | None = None
        oracle_match: bool | None = None
        oracle_out = ""
        oracle_err = ""
        if oracle_argv is not None:
            o_rc, o_out, o_err, _, _ = self._exec_measured(
                [oracle_bin, *oracle_argv], cwd=cwd, env=env, timeout=timeout
            )
            oracle_rc = o_rc
            oracle_out = o_out
            oracle_err = o_err
            if compare_stdout:
                oracle_match = (rc == o_rc) and (out.strip() == o_out.strip())
            else:
                oracle_match = rc == o_rc

        fid: str | None = None
        sev: str | None = None
        failed = False
        reasons: list[str] = []

        if "panicked at" in err or rc in (101, -11, -6):
            failed = True
            sev = "P0"
            reasons.append(f"process panic/crash (exit={rc})")
        elif expect_rc is not None and rc != expect_rc:
            failed = True
            sev = severity_on_fail
            reasons.append(f"expected exit {expect_rc}, got {rc}")

        if oracle_match is False:
            failed = True
            if sev is None:
                sev = severity_on_fail
            reasons.append(
                f"oracle mismatch (arks rc={rc} vs {oracle_bin} rc={oracle_rc}; "
                f"arks_out={out.strip()[:120]!r} vs oracle_out={oracle_out.strip()[:120]!r})"
            )

        if failed:
            title = label or f"{personality} {' '.join(argv[:3])}"
            detail = "; ".join(reasons)
            if err.strip():
                detail += f" | stderr: {err.strip()[:250]}"
            fid = self.record_friction(
                suite=suite,
                level=level,
                severity=sev or severity_on_fail,
                title=title,
                argv=argv,
                detail=detail,
                personality=personality,
            )

        entry = {
            "ts": utc_now(),
            "wave": self.wave,
            "suite": suite,
            "level": level,
            "personality": personality,
            "argv": [self.sanitize(a) for a in argv],
            "exit_code": rc,
            "duration_ms": elapsed_ms,
            "max_rss_kb": rss_kb,
            "oracle_exit_code": oracle_rc,
            "oracle_match": oracle_match,
            "fallback_used": False,
            "friction_id": fid,
            "severity": sev,
            "stderr_excerpt": self.sanitize(err.strip()[:300]),
        }
        self.telemetry.append(entry)
        return {
            "rc": rc,
            "stdout": out,
            "stderr": err,
            "duration_ms": elapsed_ms,
            "max_rss_kb": rss_kb,
            "oracle_rc": oracle_rc,
            "oracle_stdout": oracle_out,
            "oracle_stderr": oracle_err,
            "oracle_match": oracle_match,
            "ok": not failed,
            "friction_id": fid,
        }

    def run_fsck_oracle(self, suite: str, repo_dir: pathlib.Path, label: str) -> bool:
        rc, out, err, elapsed_ms, _ = self._exec_measured(
            ["git", "fsck", "--full", "--strict"], cwd=repo_dir, timeout=120
        )
        ok = rc == 0
        self.fsck_checks.append(
            {
                "suite": suite,
                "label": label,
                "ok": ok,
                "exit_code": rc,
                "duration_ms": elapsed_ms,
                "stderr": self.sanitize(err.strip()[:300]),
            }
        )
        if not ok:
            self.record_friction(
                suite=suite,
                level="D2",
                severity="P0",
                title=f"git fsck --full --strict failed after {label}",
                argv=["git", "fsck", "--full", "--strict"],
                detail=(out + "\n" + err).strip()[:400],
                personality="git",
            )
        return ok

    def make_isolated_clone(self, name: str) -> pathlib.Path:
        dest = self.tmp_root / name
        # Clone directly from the local real repository with full history/objects.
        rc, _, err, _, _ = self._exec_measured(
            ["git", "clone", "--no-hardlinks", str(self.repo_root), str(dest)],
            cwd=self.tmp_root,
            timeout=120,
        )
        if rc != 0:
            raise RuntimeError(f"failed to create isolated clone {name}: {err}")
        # Ensure origin/v1.0 and origin/main refs exist in the isolated clone just like live repo.
        for branch in ("v1.0", "main"):
            ref_rc, sha, _, _, _ = self._exec_measured(
                ["git", "rev-parse", "--verify", f"refs/remotes/origin/{branch}"],
                cwd=self.repo_root,
            )
            if ref_rc == 0 and sha.strip():
                self._exec_measured(
                    ["git", "fetch", str(self.repo_root), f"+refs/remotes/origin/{branch}:refs/remotes/origin/{branch}"],
                    cwd=dest,
                )
        # Checkout v1.0 cleanly in the isolated clone.
        self._exec_measured(["git", "checkout", "-B", "v1.0", "origin/v1.0"], cwd=dest)
        self._exec_measured(["git", "config", "user.name", OWNER_NAME], cwd=dest)
        self._exec_measured(["git", "config", "user.email", OWNER_EMAIL], cwd=dest)
        return dest

    def _owner_env(self) -> dict[str, str]:
        return {
            "GIT_AUTHOR_NAME": OWNER_NAME,
            "GIT_AUTHOR_EMAIL": OWNER_EMAIL,
            "GIT_COMMITTER_NAME": OWNER_NAME,
            "GIT_COMMITTER_EMAIL": OWNER_EMAIL,
        }

    # --- R1: Step 0 Multi-Line Sweep & Inspect (D1) ---
    def suite_r1(self) -> dict[str, Any]:
        repo = self.make_isolated_clone("r1-repo")
        checks: list[bool] = []

        # Create a local bare upstream mirror so fetch/ls-remote run deterministically offline.
        bare = self.tmp_root / "r1-upstream.git"
        self._exec_measured(["git", "clone", "--bare", "--no-hardlinks", str(repo), str(bare)], cwd=self.tmp_root)
        self._exec_measured(["git", "remote", "set-url", "origin", str(bare)], cwd=repo)

        for argv, cmp_out, lbl in [
            (["rev-parse", "--abbrev-ref", "HEAD"], True, "R1 rev-parse --abbrev-ref HEAD"),
            (["rev-parse", "--short", "HEAD"], True, "R1 rev-parse --short HEAD"),
            (["status", "--porcelain"], True, "R1 status --porcelain"),
            (["status", "-sb"], False, "R1 status -sb"),
            (["show", "origin/main:.github/release-lines.json"], True, "R1 show origin/main:.github/release-lines.json"),
            (["ls-remote", "--heads", "origin"], True, "R1 ls-remote --heads origin"),
            (["fetch", "origin", "+refs/heads/v1.0:refs/remotes/origin/v1.0"], False, "R1 fetch +refspec v1.0"),
        ]:
            r = self.run_arks(
                suite="R1",
                level="D1",
                personality="git",
                argv=argv,
                cwd=repo,
                oracle_argv=argv if cmp_out else None,
                compare_stdout=cmp_out,
                label=lbl,
            )
            checks.append(r["ok"])

        doc = self.run_arks(
            suite="R1",
            level="D1",
            personality="arks",
            argv=["doctor", "--json"],
            cwd=repo,
            label="R1 doctor --json",
            severity_on_fail="P2",
        )
        doc_ok = doc["ok"]
        if doc_ok:
            try:
                parsed = json.loads(doc["stdout"])
                if not parsed.get("repository", {}).get("detected"):
                    doc_ok = False
                    self.record_friction(
                        suite="R1",
                        level="D1",
                        severity="P2",
                        title="doctor --json failed to detect repository",
                        argv=["doctor", "--json"],
                        detail=doc["stdout"][:300],
                        personality="arks",
                    )
            except json.JSONDecodeError as exc:
                doc_ok = False
                self.record_friction(
                    suite="R1",
                    level="D1",
                    severity="P1",
                    title="doctor --json emitted invalid JSON",
                    argv=["doctor", "--json"],
                    detail=str(exc),
                    personality="arks",
                )
        checks.append(doc_ok)
        return {"passed": sum(checks), "total": len(checks)}

    # --- R2: Branch, Edit, Commit & H1-H7 Governance Gate (D2/D4) ---
    def suite_r2(self) -> dict[str, Any]:
        repo = self.make_isolated_clone("r2-repo")
        checks: list[bool] = []
        env = self._owner_env()

        r = self.run_arks(
            suite="R2",
            level="D2",
            personality="git",
            argv=["checkout", "-b", "agy/fix/dogfood-smoke", "origin/v1.0"],
            cwd=repo,
            env=env,
            label="R2 checkout -b agy/fix/dogfood-smoke origin/v1.0",
        )
        checks.append(r["ok"])

        # Add a tracked maintenance doc fixture so H1-H7 gate validates clean English + no Hangul.
        sample_file = repo / "docs" / "dogfood-smoke.txt"
        sample_file.write_text("v1.0 dogfooding maintenance smoke fixture\n", encoding="utf-8")

        r = self.run_arks(
            suite="R2",
            level="D2",
            personality="git",
            argv=["status", "--porcelain"],
            cwd=repo,
            oracle_argv=["status", "--porcelain"],
            compare_stdout=True,
            label="R2 status --porcelain with untracked file",
        )
        checks.append(r["ok"])

        r = self.run_arks(
            suite="R2",
            level="D2",
            personality="git",
            argv=["add", "docs/dogfood-smoke.txt"],
            cwd=repo,
            label="R2 add docs/dogfood-smoke.txt",
        )
        checks.append(r["ok"])

        r = self.run_arks(
            suite="R2",
            level="D2",
            personality="git",
            argv=["diff", "--cached", "--name-only"],
            cwd=repo,
            oracle_argv=["diff", "--cached", "--name-only"],
            compare_stdout=True,
            label="R2 diff --cached --name-only",
        )
        checks.append(r["ok"])

        r = self.run_arks(
            suite="R2",
            level="D2",
            personality="git",
            argv=["commit", "-m", "fix(dogfood): verify v1 maintenance commit flow"],
            cwd=repo,
            env=env,
            label="R2 commit with owner noreply identity",
        )
        checks.append(r["ok"])

        # Exact commands used by verify/scripts/agy-governance-check.py gate
        for argv, lbl in [
            (["rev-parse", "--abbrev-ref", "HEAD"], "R2 gate rev-parse --abbrev-ref HEAD"),
            (["status", "--porcelain"], "R2 gate clean status --porcelain"),
            (["rev-list", "--merges", "origin/v1.0..HEAD"], "R2 gate rev-list --merges"),
            (["rev-list", "origin/v1.0..HEAD"], "R2 gate rev-list origin/v1.0..HEAD"),
            (["show", "-s", "--format=%an <%ae>", "HEAD"], "R2 gate show author format"),
            (["show", "-s", "--format=%cn <%ce>", "HEAD"], "R2 gate show committer format"),
            (["show", "-s", "--format=%s", "HEAD"], "R2 gate show subject format"),
            (["show", "-s", "--format=%b", "HEAD"], "R2 gate show body format"),
            (["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"], "R2 gate diff-tree --no-commit-id"),
            (["diff", "--name-only", "origin/v1.0...HEAD"], "R2 gate 3-dot diff --name-only origin/v1.0...HEAD"),
            (["diff", "--stat", "origin/v1.0..HEAD"], "R2 diff --stat origin/v1.0..HEAD"),
        ]:
            res = self.run_arks(
                suite="R2",
                level="D2",
                personality="git",
                argv=argv,
                cwd=repo,
                oracle_argv=argv,
                compare_stdout=True,
                label=lbl,
            )
            checks.append(res["ok"])

        # End-to-end D4 governance gate driven purely by arks!
        gate_script = self.repo_root / "verify" / "scripts" / "agy-governance-check.py"
        gate_log = self.tmp_root / "r2-gate.jsonl"
        rc, out, err, elapsed_ms, _ = self._exec_measured(
            [
                sys.executable,
                "-I",
                str(gate_script),
                "gate",
                "--base",
                "origin/v1.0",
                "--skip-rust",
                "--vcs-bin",
                str(self.arks_bin),
                "--dogfood-log",
                str(gate_log),
                "--dogfood-wave",
                self.wave,
            ],
            cwd=repo,
            timeout=60,
        )
        gate_ok = rc == 0 and "PASS: portable pre-push gate green" in out
        if not gate_ok:
            self.record_friction(
                suite="R2",
                level="D4",
                severity="P1",
                title="agy-governance-check.py gate failed under --vcs-bin arks",
                argv=["agy-governance-check.py", "gate", "--base", "origin/v1.0", "--skip-rust", "--vcs-bin", "<arks-bin>"],
                detail=(out + "\n" + err).strip()[:500],
                personality="git",
            )
        self.telemetry.append(
            {
                "ts": utc_now(),
                "wave": self.wave,
                "suite": "R2",
                "level": "D4",
                "personality": "git",
                "argv": ["agy-governance-check.py", "gate", "--base", "origin/v1.0", "--skip-rust", "--vcs-bin", "<arks-bin>"],
                "exit_code": rc,
                "duration_ms": elapsed_ms,
                "max_rss_kb": None,
                "oracle_exit_code": 0,
                "oracle_match": gate_ok,
                "fallback_used": False,
                "friction_id": None if gate_ok else self.frictions[-1]["id"],
                "severity": None if gate_ok else "P1",
                "stderr_excerpt": self.sanitize((err or out).strip()[:300]),
            }
        )
        checks.append(gate_ok)
        checks.append(self.run_fsck_oracle("R2", repo, "R2 branch+commit+gate"))
        return {"passed": sum(checks), "total": len(checks)}

    # --- R3: Rebase, Conflict, Cherry-Pick, Stash, Worktree, Reset & Reflog (D2) ---
    def suite_r3(self) -> dict[str, Any]:
        repo = self.make_isolated_clone("r3-repo")
        checks: list[bool] = []
        env = self._owner_env()

        # Advance local v1.0 with an upstream disjoint commit, then rebase a feature branch onto it.
        (repo / "dogfood_shared.txt").write_text("line1\nline2\n", encoding="utf-8")
        self._exec_measured(["git", "add", "dogfood_shared.txt"], cwd=repo)
        self._exec_measured(["git", "commit", "-m", "chore: seed shared base"], cwd=repo, env=env)
        base_sha = self._exec_measured(["git", "rev-parse", "HEAD"], cwd=repo)[1].strip()

        # Feature branch from base_sha
        checks.append(
            self.run_arks(
                suite="R3",
                level="D2",
                personality="git",
                argv=["checkout", "-b", "agy/fix/r3-rebase", base_sha],
                cwd=repo,
                env=env,
                label="R3 checkout -b agy/fix/r3-rebase",
            )["ok"]
        )
        (repo / "dogfood_feature.txt").write_text("feature change\n", encoding="utf-8")
        self.run_arks(suite="R3", level="D2", personality="git", argv=["add", "dogfood_feature.txt"], cwd=repo, label="R3 add feature")
        checks.append(
            self.run_arks(
                suite="R3",
                level="D2",
                personality="git",
                argv=["commit", "-m", "fix(dogfood): feature commit for rebase"],
                cwd=repo,
                env=env,
                label="R3 commit feature",
            )["ok"]
        )

        # Advance v1.0 on a disjoint file
        self._exec_measured(["git", "checkout", "v1.0"], cwd=repo)
        (repo / "dogfood_upstream.txt").write_text("upstream disjoint\n", encoding="utf-8")
        self._exec_measured(["git", "add", "dogfood_upstream.txt"], cwd=repo)
        self._exec_measured(["git", "commit", "-m", "chore: upstream disjoint commit"], cwd=repo, env=env)
        upstream_sha = self._exec_measured(["git", "rev-parse", "HEAD"], cwd=repo)[1].strip()

        # Clean rebase onto v1.0
        self.run_arks(suite="R3", level="D2", personality="git", argv=["checkout", "agy/fix/r3-rebase"], cwd=repo, label="R3 checkout feature branch")
        checks.append(
            self.run_arks(
                suite="R3",
                level="D2",
                personality="git",
                argv=["rebase", "v1.0"],
                cwd=repo,
                env=env,
                label="R3 clean rebase v1.0",
            )["ok"]
        )

        # Conflict rebase -> abort -> re-run -> resolve -> continue
        self._exec_measured(["git", "checkout", "v1.0"], cwd=repo)
        (repo / "dogfood_shared.txt").write_text("line1-upstream\nline2\n", encoding="utf-8")
        self._exec_measured(["git", "add", "dogfood_shared.txt"], cwd=repo)
        self._exec_measured(["git", "commit", "-m", "chore: upstream conflict edit"], cwd=repo, env=env)

        self._exec_measured(["git", "checkout", "agy/fix/r3-rebase"], cwd=repo)
        (repo / "dogfood_shared.txt").write_text("line1-feature\nline2\n", encoding="utf-8")
        self.run_arks(suite="R3", level="D2", personality="git", argv=["add", "dogfood_shared.txt"], cwd=repo, label="R3 stage conflict edit")
        self.run_arks(
            suite="R3",
            level="D2",
            personality="git",
            argv=["commit", "-m", "fix(dogfood): feature conflict edit"],
            cwd=repo,
            env=env,
            label="R3 commit conflict edit",
        )
        # Rebase should stop with conflict (non-zero)
        r_conf = self.run_arks(
            suite="R3",
            level="D2",
            personality="git",
            argv=["rebase", "v1.0"],
            cwd=repo,
            env=env,
            expect_rc=None,
            label="R3 conflict rebase stops cleanly",
        )
        conf_stopped = r_conf["rc"] != 0
        if not conf_stopped:
            self.record_friction(
                suite="R3",
                level="D2",
                severity="P1",
                title="rebase did not report conflict on overlapping edits",
                argv=["rebase", "v1.0"],
                detail=r_conf["stdout"] + r_conf["stderr"],
            )
        checks.append(conf_stopped)

        if conf_stopped:
            checks.append(
                self.run_arks(
                    suite="R3",
                    level="D2",
                    personality="git",
                    argv=["rebase", "--abort"],
                    cwd=repo,
                    env=env,
                    label="R3 rebase --abort",
                )["ok"]
            )
            # Re-run and resolve with --continue
            self.run_arks(
                suite="R3",
                level="D2",
                personality="git",
                argv=["rebase", "v1.0"],
                cwd=repo,
                env=env,
                expect_rc=None,
                label="R3 re-trigger conflict rebase",
            )
            (repo / "dogfood_shared.txt").write_text("line1-resolved\nline2\n", encoding="utf-8")
            self.run_arks(suite="R3", level="D2", personality="git", argv=["add", "dogfood_shared.txt"], cwd=repo, label="R3 add resolved conflict")
            checks.append(
                self.run_arks(
                    suite="R3",
                    level="D2",
                    personality="git",
                    argv=["rebase", "--continue"],
                    cwd=repo,
                    env={**env, "GIT_EDITOR": "true"},
                    label="R3 rebase --continue",
                )["ok"]
            )

        # Cherry-pick from a side commit
        self._exec_measured(["git", "checkout", "-b", "agy/test/cp-src", upstream_sha], cwd=repo)
        (repo / "dogfood_cp.txt").write_text("cherry-pick payload\n", encoding="utf-8")
        self._exec_measured(["git", "add", "dogfood_cp.txt"], cwd=repo)
        self._exec_measured(["git", "commit", "-m", "fix(dogfood): cherry-pick source"], cwd=repo, env=env)
        cp_sha = self._exec_measured(["git", "rev-parse", "HEAD"], cwd=repo)[1].strip()
        self._exec_measured(["git", "checkout", "agy/fix/r3-rebase"], cwd=repo)
        checks.append(
            self.run_arks(
                suite="R3",
                level="D2",
                personality="git",
                argv=["cherry-pick", cp_sha],
                cwd=repo,
                env=env,
                label="R3 cherry-pick",
            )["ok"]
        )

        # Stash push & pop
        (repo / "dogfood_feature.txt").write_text("feature change + wip stash\n", encoding="utf-8")
        checks.append(
            self.run_arks(
                suite="R3",
                level="D2",
                personality="git",
                argv=["stash", "push", "-m", "dogfood wip"],
                cwd=repo,
                env=env,
                label="R3 stash push",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R3",
                level="D2",
                personality="git",
                argv=["stash", "pop"],
                cwd=repo,
                env=env,
                label="R3 stash pop",
            )["ok"]
        )
        # Restore working tree cleanly before worktree test
        checks.append(
            self.run_arks(
                suite="R3",
                level="D2",
                personality="git",
                argv=["checkout", "--", "dogfood_feature.txt"],
                cwd=repo,
                label="R3 checkout -- restore file",
            )["ok"]
        )

        # Worktree add -> commit inside worktree -> list -> remove
        wt_dir = self.tmp_root / "r3-worktree"
        r_wt = self.run_arks(
            suite="R3",
            level="D2",
            personality="git",
            argv=["worktree", "add", "-b", "agy/test/dogfood-wt", str(wt_dir), "v1.0"],
            cwd=repo,
            env=env,
            label="R3 worktree add -b",
        )
        checks.append(r_wt["ok"])
        if r_wt["ok"] and wt_dir.is_dir():
            (wt_dir / "wt_file.txt").write_text("worktree commit\n", encoding="utf-8")
            checks.append(
                self.run_arks(suite="R3", level="D2", personality="git", argv=["add", "wt_file.txt"], cwd=wt_dir, label="R3 worktree add file")["ok"]
            )
            checks.append(
                self.run_arks(
                    suite="R3",
                    level="D2",
                    personality="git",
                    argv=["commit", "-m", "test(dogfood): commit in linked worktree"],
                    cwd=wt_dir,
                    env=env,
                    label="R3 commit in linked worktree",
                )["ok"]
            )
            checks.append(
                self.run_arks(suite="R3", level="D2", personality="git", argv=["worktree", "list"], cwd=repo, label="R3 worktree list")["ok"]
            )
            checks.append(
                self.run_arks(
                    suite="R3",
                    level="D2",
                    personality="git",
                    argv=["worktree", "remove", str(wt_dir)],
                    cwd=repo,
                    label="R3 worktree remove",
                )["ok"]
            )

        # Reset --soft + reflog
        checks.append(
            self.run_arks(suite="R3", level="D2", personality="git", argv=["reset", "--soft", "HEAD~1"], cwd=repo, label="R3 reset --soft HEAD~1")["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R3",
                level="D2",
                personality="git",
                argv=["commit", "-m", "fix(dogfood): recommit after soft reset"],
                cwd=repo,
                env=env,
                label="R3 recommit after soft reset",
            )["ok"]
        )
        checks.append(
            self.run_arks(suite="R3", level="D2", personality="git", argv=["reflog", "-n", "5"], cwd=repo, label="R3 reflog -n 5")["ok"]
        )

        checks.append(self.run_fsck_oracle("R3", repo, "R3 rebase+cherry-pick+stash+worktree+reset"))
        return {"passed": sum(checks), "total": len(checks)}

    # --- R4: Remote Sync, Local arks serve Mirror, Auth, insteadOf, --force-with-lease (D3) ---
    def suite_r4(self) -> dict[str, Any]:
        checks: list[bool] = []
        env = self._owner_env()

        # Create a compact but real-commit bare repo seeded from v1.0 tip history to keep push/clone snappy.
        seed = self.tmp_root / "r4-seed"
        bare = self.tmp_root / "r4-mirror.git"
        self._exec_measured(["git", "init", "-b", "v1.0", str(seed)], cwd=self.tmp_root)
        self._exec_measured(["git", "config", "user.name", OWNER_NAME], cwd=seed)
        self._exec_measured(["git", "config", "user.email", OWNER_EMAIL], cwd=seed)
        (seed / "README.md").write_text("# r4 mirror seed\n", encoding="utf-8")
        self._exec_measured(["git", "add", "README.md"], cwd=seed)
        self._exec_measured(["git", "commit", "-m", "chore: seed r4 mirror"], cwd=seed, env=env)
        self._exec_measured(["git", "clone", "--bare", str(seed), str(bare)], cwd=self.tmp_root)

        port = free_port()
        listen = f"127.0.0.1:{port}"
        srv_err = self.tmp_root / "r4-serve.err"
        srv_proc = subprocess.Popen(
            [
                str(self.arks_bin),
                "serve-http",
                "--listen",
                listen,
                "--basic-auth",
                "maint:dogfood-secret",
                str(bare),
            ],
            cwd=str(self.tmp_root),
            stdout=subprocess.DEVNULL,
            stderr=open(srv_err, "w", encoding="utf-8"),
            text=True,
        )
        self._bg_procs.append(srv_proc)
        if not wait_port(port, timeout_s=10.0):
            self.record_friction(
                suite="R4",
                level="D3",
                severity="P1",
                title="arks serve-http failed to listen on loopback port",
                argv=["serve-http", "--listen", listen, "--basic-auth", "<redacted>", "<tmp>/r4-mirror.git"],
                detail=srv_err.read_text(encoding="utf-8", errors="ignore")[:300],
                personality="arks",
            )
            return {"passed": 0, "total": 1}

        auth_url = f"http://maint:dogfood-secret@{listen}/r4-mirror.git"
        plain_url = f"http://{listen}/r4-mirror.git"
        clone_a = self.tmp_root / "r4-clone-a"
        clone_b = self.tmp_root / "r4-clone-b"

        # 1. Clone with HTTP Basic Auth
        r_clone = self.run_arks(
            suite="R4",
            level="D3",
            personality="git",
            argv=["clone", auth_url, str(clone_a)],
            cwd=self.tmp_root,
            label="R4 Smart HTTP clone with Basic Auth",
        )
        checks.append(r_clone["ok"])
        if not r_clone["ok"]:
            return {"passed": sum(checks), "total": len(checks)}

        # 2. Fetch with force refspec
        checks.append(
            self.run_arks(
                suite="R4",
                level="D3",
                personality="git",
                argv=["fetch", "origin", "+refs/heads/v1.0:refs/remotes/origin/v1.0"],
                cwd=clone_a,
                label="R4 Smart HTTP fetch +refspec",
            )["ok"]
        )

        # 3. Create branch, commit, push -u
        self.run_arks(suite="R4", level="D3", personality="git", argv=["checkout", "-b", "agy/fix/r4-remote"], cwd=clone_a, label="R4 checkout -b")
        (clone_a / "remote_probe.txt").write_text("v1 remote push probe\n", encoding="utf-8")
        self.run_arks(suite="R4", level="D3", personality="git", argv=["add", "remote_probe.txt"], cwd=clone_a, label="R4 add")
        self.run_arks(
            suite="R4",
            level="D3",
            personality="git",
            argv=["commit", "-m", "fix(remote): verify smart-http push"],
            cwd=clone_a,
            env=env,
            label="R4 commit",
        )
        checks.append(
            self.run_arks(
                suite="R4",
                level="D3",
                personality="git",
                argv=["push", "-u", "origin", "agy/fix/r4-remote"],
                cwd=clone_a,
                label="R4 push -u origin agy/fix/r4-remote",
            )["ok"]
        )

        # 4. Amend & push --force-with-lease
        (clone_a / "remote_probe.txt").write_text("v1 remote push probe amended\n", encoding="utf-8")
        self.run_arks(suite="R4", level="D3", personality="git", argv=["add", "remote_probe.txt"], cwd=clone_a, label="R4 stage amend")
        self.run_arks(
            suite="R4",
            level="D3",
            personality="git",
            argv=["commit", "--amend", "-m", "fix(remote): verify force-with-lease push"],
            cwd=clone_a,
            env=env,
            label="R4 commit --amend",
        )
        checks.append(
            self.run_arks(
                suite="R4",
                level="D3",
                personality="git",
                argv=["push", "--force-with-lease", "origin", "agy/fix/r4-remote"],
                cwd=clone_a,
                label="R4 push --force-with-lease",
            )["ok"]
        )

        # 5. Annotated tag + push tag
        checks.append(
            self.run_arks(
                suite="R4",
                level="D3",
                personality="git",
                argv=["tag", "-a", "v0.0.0-dogfood", "-m", "dogfood tag"],
                cwd=clone_a,
                env=env,
                label="R4 tag -a",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R4",
                level="D3",
                personality="git",
                argv=["push", "origin", "v0.0.0-dogfood"],
                cwd=clone_a,
                label="R4 push tag",
            )["ok"]
        )

        # 6. Second clone + pull --ff-only after upstream advances
        checks.append(
            self.run_arks(
                suite="R4",
                level="D3",
                personality="git",
                argv=["clone", auth_url, str(clone_b)],
                cwd=self.tmp_root,
                label="R4 second clone",
            )["ok"]
        )
        self.run_arks(suite="R4", level="D3", personality="git", argv=["checkout", "v1.0"], cwd=clone_a, label="R4 checkout v1.0")
        (clone_a / "pull_check.txt").write_text("ff pull\n", encoding="utf-8")
        self.run_arks(suite="R4", level="D3", personality="git", argv=["add", "pull_check.txt"], cwd=clone_a, label="R4 add pull_check")
        self.run_arks(
            suite="R4",
            level="D3",
            personality="git",
            argv=["commit", "-m", "fix(remote): advance v1.0 for pull"],
            cwd=clone_a,
            env=env,
            label="R4 commit pull_check",
        )
        self.run_arks(suite="R4", level="D3", personality="git", argv=["push", "origin", "v1.0"], cwd=clone_a, label="R4 push v1.0")
        checks.append(
            self.run_arks(
                suite="R4",
                level="D3",
                personality="git",
                argv=["pull", "--ff-only", "origin", "v1.0"],
                cwd=clone_b,
                label="R4 pull --ff-only",
            )["ok"]
        )

        # 7. url.<base>.insteadOf rewrite test (cloud-agent-dropin SoT T3)
        self.run_arks(
            suite="R4",
            level="D3",
            personality="git",
            argv=["config", f"url.{auth_url.rsplit('/', 1)[0]}/.insteadOf", "arks-alias://"],
            cwd=clone_a,
            label="R4 config url.<base>.insteadOf",
        )
        checks.append(
            self.run_arks(
                suite="R4",
                level="D3",
                personality="git",
                argv=["ls-remote", "--heads", "arks-alias://r4-mirror.git"],
                cwd=clone_a,
                severity_on_fail="P2",
                label="R4 ls-remote via url.<base>.insteadOf",
            )["ok"]
        )

        # 8. http.extraHeader Authorization against Basic-Auth-protected server
        import base64

        basic_b64 = base64.b64encode(b"maint:dogfood-secret").decode("ascii")
        checks.append(
            self.run_arks(
                suite="R4",
                level="D3",
                personality="git",
                argv=["-c", f"http.extraHeader=Authorization: Basic {basic_b64}", "ls-remote", "--heads", plain_url],
                cwd=clone_a,
                severity_on_fail="P2",
                label="R4 ls-remote via -c http.extraHeader",
            )["ok"]
        )

        checks.append(self.run_fsck_oracle("R4", clone_a, "R4 client clone"))
        checks.append(self.run_fsck_oracle("R4", bare, "R4 bare server mirror"))
        return {"passed": sum(checks), "total": len(checks)}

    # --- R5: arks hub / gh Personality Governance & PR Operations (D3/D4) ---
    def suite_r5(self) -> dict[str, Any]:
        checks: list[bool] = []
        forge_data = self.tmp_root / "r5-forge-data"
        forge_data.mkdir(parents=True, exist_ok=True)
        forge_port = free_port()
        forge_listen = f"127.0.0.1:{forge_port}"
        forge_url = f"http://{forge_listen}"
        forge_err = self.tmp_root / "r5-forge.err"

        # Isolated repo for R5 with origin pointing at local forge + clean HOME so host configs don't interfere.
        r5_home = self.tmp_root / "r5-home"
        r5_home.mkdir(parents=True, exist_ok=True)
        r5_repo = self.tmp_root / "r5-repo"
        self._exec_measured(["git", "init", "-b", "v1.0", str(r5_repo)], cwd=self.tmp_root)
        self._exec_measured(["git", "remote", "add", "origin", f"{forge_url}/local/dogfood.git"], cwd=r5_repo)

        srv_proc = subprocess.Popen(
            [
                str(self.arks_bin),
                "serve",
                "--no-ssh",
                "--no-http",
                "--forge-listen",
                forge_listen,
                "--forge-data",
                str(forge_data),
                str(r5_repo),
            ],
            cwd=str(self.tmp_root),
            stdout=subprocess.DEVNULL,
            stderr=open(forge_err, "w", encoding="utf-8"),
            text=True,
        )
        self._bg_procs.append(srv_proc)
        if not wait_port(forge_port, timeout_s=10.0):
            self.record_friction(
                suite="R5",
                level="D3",
                severity="P1",
                title="arks serve --forge-listen failed to start",
                argv=["serve", "--no-ssh", "--no-http", "--forge-listen", forge_listen],
                detail=forge_err.read_text(encoding="utf-8", errors="ignore")[:300],
                personality="arks",
            )
            return {"passed": 0, "total": 1}

        base_hub_env = {
            "HOME": str(r5_home),
            "ARKS_HUB_API": forge_url,
            "ARKS_HUB_CLIENT_STATE": str(r5_home / "hub-state.json"),
        }

        # 1. Login against local forge to mint a real token
        r_login = self.run_arks(
            suite="R5",
            level="D3",
            personality="gh",
            argv=["auth", "login"],
            cwd=r5_repo,
            env=base_hub_env,
            label="R5 gh auth login (local forge)",
        )
        checks.append(r_login["ok"])

        token_file = r5_home / ".config" / "arks" / "hub-token"
        minted_token = token_file.read_text(encoding="utf-8").strip() if token_file.is_file() else ""

        # 2. Verify GH_TOKEN / GITHUB_TOKEN env compatibility (without hub-token file!)
        gh_token_home = self.tmp_root / "r5-gh-token-home"
        gh_token_home.mkdir(parents=True, exist_ok=True)
        gh_token_env = {
            "HOME": str(gh_token_home),
            "ARKS_HUB_API": forge_url,
            "ARKS_HUB_CLIENT_STATE": str(gh_token_home / "hub-state.json"),
            "GH_TOKEN": minted_token,
        }
        r_tok = self.run_arks(
            suite="R5",
            level="D3",
            personality="gh",
            argv=["repo", "create", "dogfood", "--public", "--description", "r5 dogfood forge"],
            cwd=r5_repo,
            env=gh_token_env,
            severity_on_fail="P2",
            label="R5 gh auth via GH_TOKEN env var (no hub-token file)",
        )
        checks.append(r_tok["ok"])
        if not r_tok["ok"]:
            # Create the repo using minted token file so downstream R5 checks still measure every gap.
            self.run_arks(
                suite="R5",
                level="D3",
                personality="gh",
                argv=["repo", "create", "dogfood", "--public", "--description", "r5 dogfood forge"],
                cwd=r5_repo,
                env=base_hub_env,
                label="R5 repo create (with hub-token file)",
            )

        # 3. Auto-detect owner/repo from .git/config remote.origin.url WITHOUT -R / ARKS_HUB_REPO!
        r_auto = self.run_arks(
            suite="R5",
            level="D3",
            personality="gh",
            argv=["pr", "list", "--state", "open", "--limit", "10", "--json", "number,title"],
            cwd=r5_repo,
            env=base_hub_env,
            severity_on_fail="P2",
            label="R5 pr list auto-detecting owner/repo from remote.origin.url",
        )
        checks.append(r_auto["ok"])

        # 4. Seed a PR and issue using -R local/dogfood, then run exact agy-governance-check.py queries!
        pr_body = (
            "## Summary\n\n- Dogfood PR\n\n## Parallel Lease\n\n"
            "- **Runtime:** agy\n- **Tier:** Tier B\n- **Lane:** L-verify\n"
            "- **Hot files touched:** none\n- **Base tip:** `0000000`\n"
            "- **Port-Waiver:** local dogfood test\n\n## Verification\n\n- ok\n\n## Class\n\n- **Level:** A0\n"
        )
        r_prc = self.run_arks(
            suite="R5",
            level="D3",
            personality="gh",
            argv=[
                "pr",
                "create",
                "-R",
                "local/dogfood",
                "--base",
                "v1.0",
                "--head",
                "agy/verify/r5-probe",
                "--title",
                "test(dogfood): r5 local forge pr",
                "--body",
                pr_body,
            ],
            cwd=r5_repo,
            env=base_hub_env,
            label="R5 pr create",
        )
        checks.append(r_prc["ok"])

        # Exact JSON queries used by agy-governance-check.py sweep & pr-check!
        for argv, lbl, sev in [
            (
                [
                    "pr",
                    "list",
                    "-R",
                    "local/dogfood",
                    "--state",
                    "open",
                    "--limit",
                    "100",
                    "--json",
                    "number,title,baseRefName,headRefName,isDraft,mergeable,mergeStateStatus,labels,body,files",
                ],
                "R5 governance pr list --json",
                "P1",
            ),
            (
                [
                    "pr",
                    "view",
                    "1",
                    "-R",
                    "local/dogfood",
                    "--json",
                    "baseRefName,headRefName,body,files",
                ],
                "R5 governance pr view --json",
                "P1",
            ),
            (
                [
                    "pr",
                    "list",
                    "-R",
                    "local/dogfood",
                    "--state",
                    "open",
                    "--json",
                    "number,title",
                    "--jq",
                    ".[0].title",
                ],
                "R5 pr list --json --jq",
                "P2",
            ),
            (
                [
                    "issue",
                    "list",
                    "-R",
                    "local/dogfood",
                    "--state",
                    "open",
                    "--label",
                    "port-conflict",
                    "--limit",
                    "50",
                    "--json",
                    "number,title,url",
                ],
                "R5 governance issue list --label --json",
                "P1",
            ),
            (
                [
                    "run",
                    "list",
                    "-R",
                    "local/dogfood",
                    "--branch",
                    "v1.0",
                    "--limit",
                    "15",
                    "--json",
                    "workflowName,headSha,status,conclusion,createdAt",
                ],
                "R5 governance run list --branch --json",
                "P1",
            ),
            (
                [
                    "api",
                    "repos/local/dogfood/branches",
                    "--paginate",
                ],
                "R5 governance api repos/.../branches --paginate",
                "P1",
            ),
        ]:
            res = self.run_arks(
                suite="R5",
                level="D3",
                personality="gh",
                argv=argv,
                cwd=r5_repo,
                env=base_hub_env,
                severity_on_fail=sev,
                label=lbl,
            )
            ok = res["ok"]
            if ok and "--json" in argv and "--jq" not in argv:
                try:
                    json.loads(res["stdout"])
                except json.JSONDecodeError as exc:
                    ok = False
                    self.record_friction(
                        suite="R5",
                        level="D3",
                        severity="P1",
                        title=f"{lbl} emitted non-JSON stdout",
                        argv=argv,
                        detail=f"{exc}: {res['stdout'][:200]}",
                        personality="gh",
                    )
            checks.append(ok)

        # 5. End-to-end D4 agy-governance-check.py sweep --no-fetch --vcs-bin arks --forge-bin arks
        # Set up minimal .github/release-lines.json in r5_repo so sweep runs against local forge cleanly.
        (r5_repo / ".github").mkdir(exist_ok=True)
        (r5_repo / ".github" / "release-lines.json").write_text(
            json.dumps(
                {
                    "schema_version": 1,
                    "lines": [{"id": "v1.0", "branch": "v1.0", "status": "maintenance"}],
                    "governance": {"max_open_agent_prs_per_base": 3, "max_open_agent_prs_total": 6},
                }
            ),
            encoding="utf-8",
        )
        sweep_script = self.repo_root / "verify" / "scripts" / "agy-governance-check.py"
        sweep_log = self.tmp_root / "r5-sweep.jsonl"
        rc, out, err, elapsed_ms, _ = self._exec_measured(
            [
                sys.executable,
                "-I",
                str(sweep_script),
                "sweep",
                "--repo",
                "local/dogfood",
                "--no-fetch",
                "--vcs-bin",
                str(self.arks_bin),
                "--forge-bin",
                str(self.arks_bin),
                "--dogfood-log",
                str(sweep_log),
                "--dogfood-wave",
                self.wave,
            ],
            cwd=r5_repo,
            env=base_hub_env,
            timeout=60,
        )
        sweep_ok = rc == 0 and "== agy Step 0 Multi-Line Pre-Flight Sweep ==" in out
        if not sweep_ok:
            self.record_friction(
                suite="R5",
                level="D4",
                severity="P1",
                title="agy-governance-check.py sweep failed under --vcs-bin/--forge-bin arks",
                argv=["agy-governance-check.py", "sweep", "--repo", "local/dogfood", "--no-fetch", "--vcs-bin", "<arks-bin>", "--forge-bin", "<arks-bin>"],
                detail=(out + "\n" + err).strip()[:500],
                personality="gh",
            )
        self.telemetry.append(
            {
                "ts": utc_now(),
                "wave": self.wave,
                "suite": "R5",
                "level": "D4",
                "personality": "gh",
                "argv": ["agy-governance-check.py", "sweep", "--repo", "local/dogfood", "--no-fetch", "--vcs-bin", "<arks-bin>", "--forge-bin", "<arks-bin>"],
                "exit_code": rc,
                "duration_ms": elapsed_ms,
                "max_rss_kb": None,
                "oracle_exit_code": 0,
                "oracle_match": sweep_ok,
                "fallback_used": False,
                "friction_id": None if sweep_ok else self.frictions[-1]["id"],
                "severity": None if sweep_ok else "P1",
                "stderr_excerpt": self.sanitize((err or out).strip()[:300]),
            }
        )
        checks.append(sweep_ok)

        # 6. Optional read-only live GitHub API probe (host advisory only; skipped cleanly when --skip-github-probe)
        if not self.skip_github_probe:
            gh_probe_home = self.tmp_root / "r5-live-gh-home"
            gh_probe_home.mkdir(parents=True, exist_ok=True)
            # Probe whether arks hub auto-routes to https://api.github.com from real repo origin when ARKS_HUB_API is unset!
            live_env = {"HOME": str(gh_probe_home)}
            for k in ("ARKS_HUB_API", "ARKS_HUB_REPO", "ARKS_HUB_TOKEN_FILE", "ARKS_HUB_TOKEN"):
                live_env[k] = ""
            # Test without explicit ARKS_HUB_API from real repo root!
            # Remove empty overrides from child env via a clean copy:
            clean_env = {k: v for k, v in os.environ.items() if k not in ("ARKS_HUB_API", "ARKS_HUB_REPO", "ARKS_HUB_TOKEN_FILE")}
            clean_env["HOME"] = str(gh_probe_home)
            # Supply read-only token if gh auth token is available on host (never printed/logged).
            tok_rc, tok_out, _, _, _ = self._exec_measured(["gh", "auth", "token"], cwd=self.repo_root, timeout=10)
            if tok_rc == 0 and tok_out.strip():
                clean_env["GH_TOKEN"] = tok_out.strip()

            t0 = time.perf_counter()
            proc = subprocess.run(
                [
                    str(self.arks_bin),
                    "pr",
                    "list",
                    "--state",
                    "open",
                    "--limit",
                    "3",
                    "--json",
                    "number,title,baseRefName,headRefName",
                ],
                cwd=str(self.repo_root),
                env={**clean_env, "ARKS_PERSONALITY": "gh"},
                text=True,
                capture_output=True,
                timeout=30,
            )
            elapsed = round((time.perf_counter() - t0) * 1000.0, 2)
            live_ok = proc.returncode == 0
            if live_ok:
                try:
                    data = json.loads(proc.stdout)
                    if not isinstance(data, list):
                        live_ok = False
                except json.JSONDecodeError:
                    live_ok = False
            fid = None
            if not live_ok:
                fid = self.record_friction(
                    suite="R5",
                    level="D3",
                    severity="P2",
                    title="gh pr list without ARKS_HUB_API failed against real github.com repo origin",
                    argv=["pr", "list", "--state", "open", "--limit", "3", "--json", "number,title,baseRefName,headRefName"],
                    detail=(proc.stderr or proc.stdout).strip()[:400],
                    personality="gh",
                )
            self.telemetry.append(
                {
                    "ts": utc_now(),
                    "wave": self.wave,
                    "suite": "R5",
                    "level": "D3",
                    "personality": "gh",
                    "argv": ["pr", "list", "--state", "open", "--limit", "3", "--json", "number,title,baseRefName,headRefName"],
                    "exit_code": proc.returncode,
                    "duration_ms": elapsed,
                    "max_rss_kb": None,
                    "oracle_exit_code": 0,
                    "oracle_match": live_ok,
                    "fallback_used": False,
                    "friction_id": fid,
                    "severity": None if live_ok else "P2",
                    "stderr_excerpt": self.sanitize((proc.stderr or "").strip()[:300]),
                }
            )
            checks.append(live_ok)

        return {"passed": sum(checks), "total": len(checks)}

    # --- R6: arks shim, arks doctor & arks lease Ergonomics (D1/D2) ---
    def suite_r6(self) -> dict[str, Any]:
        repo = self.make_isolated_clone("r6-repo")
        checks: list[bool] = []
        shim_dir = self.tmp_root / "r6-shims"

        # 1. shim install / status / execution / uninstall
        checks.append(
            self.run_arks(
                suite="R6",
                level="D1",
                personality="arks",
                argv=["shim", "install", "--dir", str(shim_dir)],
                cwd=repo,
                label="R6 shim install --dir",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R6",
                level="D1",
                personality="arks",
                argv=["shim", "status", "--dir", str(shim_dir)],
                cwd=repo,
                label="R6 shim status --dir",
            )["ok"]
        )
        # Verify invoked symlink dispatches git & gh personalities
        exe_suffix = ".exe" if os.name == "nt" else ""
        for shim_name, expect_substr in [("git", "git version"), ("gh", "gh version")]:
            shim_path = shim_dir / f"{shim_name}{exe_suffix}"
            if shim_path.exists():
                rc, out, err, elapsed_ms, _ = self._exec_measured([str(shim_path), "--version"], cwd=repo)
                ok = rc == 0 and expect_substr in (out + err).lower()
                fid = None
                if not ok:
                    fid = self.record_friction(
                        suite="R6",
                        level="D1",
                        severity="P1",
                        title=f"shim {shim_name} --version failed or wrong banner",
                        argv=[shim_name, "--version"],
                        detail=(out + err).strip()[:300],
                        personality=shim_name,
                    )
                self.telemetry.append(
                    {
                        "ts": utc_now(),
                        "wave": self.wave,
                        "suite": "R6",
                        "level": "D1",
                        "personality": shim_name,
                        "argv": [shim_name, "--version"],
                        "exit_code": rc,
                        "duration_ms": elapsed_ms,
                        "max_rss_kb": None,
                        "oracle_exit_code": 0,
                        "oracle_match": ok,
                        "fallback_used": False,
                        "friction_id": fid,
                        "severity": None if ok else "P1",
                        "stderr_excerpt": self.sanitize(err.strip()[:300]),
                    }
                )
                checks.append(ok)
            else:
                checks.append(False)

        checks.append(
            self.run_arks(
                suite="R6",
                level="D1",
                personality="arks",
                argv=["shim", "uninstall", "--dir", str(shim_dir)],
                cwd=repo,
                label="R6 shim uninstall --dir",
            )["ok"]
        )

        # 2. Selective shim install (--only git) ergonomics probe
        sel_dir = self.tmp_root / "r6-shims-only-git"
        r_only = self.run_arks(
            suite="R6",
            level="D1",
            personality="arks",
            argv=["shim", "install", "--only", "git", "--dir", str(sel_dir)],
            cwd=repo,
            severity_on_fail="P2",
            label="R6 shim install --only git",
        )
        only_ok = r_only["ok"] and (sel_dir / f"git{exe_suffix}").exists() and not (sel_dir / f"gh{exe_suffix}").exists()
        if r_only["ok"] and not only_ok:
            self.record_friction(
                suite="R6",
                level="D1",
                severity="P2",
                title="shim install --only git did not isolate git symlink",
                argv=["shim", "install", "--only", "git", "--dir", "<tmp>"],
                detail=f"git_exists={(sel_dir / f'git{exe_suffix}').exists()}, gh_exists={(sel_dir / f'gh{exe_suffix}').exists()}",
                personality="arks",
            )
        checks.append(only_ok)

        # 3. doctor --json dogfooding readiness fields (shim/path/remote)
        r_doc = self.run_arks(
            suite="R6",
            level="D1",
            personality="arks",
            argv=["doctor", "--json"],
            cwd=repo,
            severity_on_fail="P2",
            label="R6 doctor --json readiness check",
        )
        doc_ready_ok = False
        if r_doc["ok"]:
            try:
                dj = json.loads(r_doc["stdout"])
                # Check if doctor reports shim / PATH precedence diagnostics for real dogfooding
                if "shims" in dj or "dogfood" in dj:
                    doc_ready_ok = True
                else:
                    self.record_friction(
                        suite="R6",
                        level="D1",
                        severity="P2",
                        title="doctor --json lacks shim/PATH/remote dogfooding readiness diagnostics",
                        argv=["doctor", "--json"],
                        detail=f"keys present: {sorted(dj.keys())}",
                        personality="arks",
                    )
            except json.JSONDecodeError:
                pass
        checks.append(doc_ready_ok)

        # 4. Durable v1 resource lease lifecycle (grant -> double-grant conflict -> inspect --json -> release -> expire)
        checks.append(
            self.run_arks(
                suite="R6",
                level="D2",
                personality="arks",
                argv=["lease", "grant", "lane:v1.0:L-verify", "--holder", "session-a", "--ttl-secs", "60"],
                cwd=repo,
                label="R6 lease grant",
            )["ok"]
        )
        # Contending holder MUST fail closed!
        r_contend = self.run_arks(
            suite="R6",
            level="D2",
            personality="arks",
            argv=["lease", "grant", "lane:v1.0:L-verify", "--holder", "session-b", "--ttl-secs", "60"],
            cwd=repo,
            expect_rc=None,
            label="R6 lease contention fail-closed",
        )
        contend_ok = r_contend["rc"] != 0
        if not contend_ok:
            self.record_friction(
                suite="R6",
                level="D2",
                severity="P0",
                title="lease grant allowed conflicting second holder on same resource",
                argv=["lease", "grant", "lane:v1.0:L-verify", "--holder", "session-b"],
                detail=r_contend["stdout"] + r_contend["stderr"],
                personality="arks",
            )
        checks.append(contend_ok)

        r_insp = self.run_arks(
            suite="R6",
            level="D2",
            personality="arks",
            argv=["lease", "inspect", "--json"],
            cwd=repo,
            label="R6 lease inspect --json",
        )
        checks.append(r_insp["ok"])

        # Check lease text output for internal Specfold/program jargon (P3 UX hygiene)
        r_insp_txt = self.run_arks(
            suite="R6",
            level="D2",
            personality="arks",
            argv=["lease", "inspect"],
            cwd=repo,
            label="R6 lease inspect user output",
        )
        jargon_clean = True
        for bad in ("AGENT-004", "L3 HighConcurrency", "opt-in claimed shape"):
            if bad in r_insp_txt["stdout"]:
                jargon_clean = False
                self.record_friction(
                    suite="R6",
                    level="D2",
                    severity="P3",
                    title=f"lease inspect leaks internal jargon ({bad})",
                    argv=["lease", "inspect"],
                    detail=r_insp_txt["stdout"][:300],
                    personality="arks",
                )
                break
        checks.append(r_insp_txt["ok"] and jargon_clean)

        checks.append(
            self.run_arks(
                suite="R6",
                level="D2",
                personality="arks",
                argv=["lease", "release", "lane:v1.0:L-verify", "--holder", "session-a"],
                cwd=repo,
                label="R6 lease release",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R6",
                level="D2",
                personality="arks",
                argv=["lease", "expire", "--json"],
                cwd=repo,
                label="R6 lease expire --json",
            )["ok"]
        )
        return {"passed": sum(checks), "total": len(checks)}

    # --- R7: Real Repository Performance & Memory Profile (D1) ---
    def suite_r7(self) -> dict[str, Any]:
        repo = self.make_isolated_clone("r7-perf-repo")
        workloads = [
            ("status --porcelain", ["status", "--porcelain"]),
            ("diff HEAD~5..HEAD --stat", ["diff", "HEAD~5..HEAD", "--stat"]),
            ("log -n 50 --oneline", ["log", "-n", "50", "--oneline"]),
            ("grep -n RefUpdateGate", ["grep", "-n", "RefUpdateGate"]),
            ("blame Cargo.toml", ["blame", "Cargo.toml"]),
            ("rev-list --count HEAD", ["rev-list", "--count", "HEAD"]),
            ("diff-tree -r HEAD", ["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]),
            ("show origin/main:.github/release-lines.json", ["show", "origin/main:.github/release-lines.json"]),
        ]
        checks: list[bool] = []
        repeats = 3
        for name, argv in workloads:
            arks_times: list[float] = []
            git_times: list[float] = []
            arks_rss: list[int] = []
            git_rss: list[int] = []
            arks_rc = 0
            git_rc = 0
            for _ in range(repeats):
                rc_a, _, err_a, ms_a, rss_a = self._exec_measured(
                    [str(self.arks_bin), *argv],
                    cwd=repo,
                    env={"ARKS_PERSONALITY": "git"},
                    timeout=60,
                )
                rc_g, _, _, ms_g, rss_g = self._exec_measured(["git", *argv], cwd=repo, timeout=60)
                arks_rc = rc_a
                git_rc = rc_g
                arks_times.append(ms_a)
                git_times.append(ms_g)
                if rss_a is not None:
                    arks_rss.append(rss_a)
                if rss_g is not None:
                    git_rss.append(rss_g)

            a_med = round(statistics.median(arks_times), 2)
            g_med = round(statistics.median(git_times), 2)
            ratio = round(a_med / max(g_med, 0.1), 2)
            a_rss = max(arks_rss) if arks_rss else None
            g_rss = max(git_rss) if git_rss else None

            row = {
                "workload": name,
                "argv": argv,
                "arks_median_ms": a_med,
                "git_median_ms": g_med,
                "ratio": ratio,
                "arks_max_rss_kb": a_rss,
                "git_max_rss_kb": g_rss,
                "arks_rc": arks_rc,
                "git_rc": git_rc,
            }
            self.r7_benchmarks.append(row)

            ok = arks_rc == git_rc
            if not ok:
                self.record_friction(
                    suite="R7",
                    level="D1",
                    severity="P1",
                    title=f"R7 workload exit mismatch: {name}",
                    argv=argv,
                    detail=f"arks_rc={arks_rc}, git_rc={git_rc}",
                )
            elif ratio > 1.50 and (a_med - g_med) > 25.0:
                self.record_friction(
                    suite="R7",
                    level="D1",
                    severity="P3",
                    title=f"R7 latency hotspot: {name} ({ratio}x stock git)",
                    argv=argv,
                    detail=f"arks={a_med}ms vs git={g_med}ms (ratio={ratio}x, rss={a_rss}kB)",
                )
            checks.append(ok)
        return {"passed": sum(checks), "total": len(checks)}

    # --- R8: Pack A — Merge Conflicts, rerere, Patch Exchange & Checkout Ergonomics (D2) ---
    def suite_r8(self) -> dict[str, Any]:
        repo = self.make_isolated_clone("r8-pack-a-merge")
        checks: list[bool] = []
        env = {**self._owner_env(), "GIT_EDITOR": "true", "EDITOR": "true"}

        # 1. Branch creation via `switch -c` / `switch` and conflicting 3-way setup
        r = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["switch", "-c", "pack-a-base"],
            cwd=repo,
            env=env,
            label="R8 switch -c pack-a-base",
        )
        checks.append(r["ok"])

        merge_file = repo / "pack_a_merge.txt"
        merge_file.write_text("line1\nshared\nline3\n", encoding="utf-8")
        self.run_arks(suite="R8", level="D2", personality="git", argv=["add", "pack_a_merge.txt"], cwd=repo, label="R8 add base")
        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["commit", "-m", "chore(pack-a): seed merge base"],
            cwd=repo,
            env=env,
            label="R8 commit base",
        )
        base_seed_oid = self._exec_measured(["git", "rev-parse", "HEAD"], cwd=repo)[1].strip()

        self.run_arks(suite="R8", level="D2", personality="git", argv=["switch", "-c", "pack-a-side"], cwd=repo, label="R8 switch -c pack-a-side")
        merge_file.write_text("line1\nside-change\nline3\n", encoding="utf-8")
        self.run_arks(suite="R8", level="D2", personality="git", argv=["add", "pack_a_merge.txt"], cwd=repo, label="R8 add side")
        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["commit", "-m", "feat(pack-a): side branch change"],
            cwd=repo,
            env=env,
            label="R8 commit side",
        )

        checks.append(
            self.run_arks(
                suite="R8",
                level="D2",
                personality="git",
                argv=["switch", "pack-a-base"],
                cwd=repo,
                label="R8 switch pack-a-base",
            )["ok"]
        )
        merge_file.write_text("line1\nbase-change\nline3\n", encoding="utf-8")
        self.run_arks(suite="R8", level="D2", personality="git", argv=["add", "pack_a_merge.txt"], cwd=repo, label="R8 add base edit")
        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["commit", "-m", "feat(pack-a): base branch change"],
            cwd=repo,
            env=env,
            label="R8 commit base edit",
        )
        pre_merge_oid = self._exec_measured(["git", "rev-parse", "HEAD"], cwd=repo)[1].strip()

        # Enable rerere before conflicting merges
        self.run_arks(suite="R8", level="D2", personality="git", argv=["config", "rerere.enabled", "true"], cwd=repo, label="R8 enable rerere")

        # 2. Conflicting 3-way merge -> must fail with conflict markers, then `merge --abort`
        r_m1 = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["merge", "pack-a-side"],
            cwd=repo,
            env=env,
            expect_rc=None,
            label="R8 conflicting 3-way merge",
        )
        m1_text = merge_file.read_text(encoding="utf-8", errors="ignore") if merge_file.is_file() else ""
        m1_ok = r_m1["rc"] != 0 and "<<<<<<<" in m1_text and "=======" in m1_text and ">>>>>>>" in m1_text
        if not m1_ok:
            self.record_friction(
                suite="R8",
                level="D2",
                severity="P1",
                title="R8 conflicting merge did not fail with standard conflict markers",
                argv=["merge", "pack-a-side"],
                detail=f"rc={r_m1['rc']} file={m1_text[:200]} stderr={r_m1['stderr'][:200]}",
            )
        checks.append(m1_ok)

        r_ab = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["merge", "--abort"],
            cwd=repo,
            env=env,
            label="R8 merge --abort",
        )
        ab_clean = self._exec_measured(["git", "status", "--porcelain"], cwd=repo)[1].strip() == ""
        ab_ok = r_ab["ok"] and ab_clean and "base-change" in merge_file.read_text(encoding="utf-8", errors="ignore")
        if r_ab["ok"] and not ab_ok:
            self.record_friction(
                suite="R8",
                level="D2",
                severity="P1",
                title="R8 merge --abort left dirty worktree or wrong content",
                argv=["merge", "--abort"],
                detail=f"clean={ab_clean} content={merge_file.read_text(encoding='utf-8', errors='ignore')[:200]}",
            )
        checks.append(ab_ok)

        # 3. Conflict resolution + `merge --continue` (creates 2-parent merge commit & records rerere)
        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["merge", "pack-a-side"],
            cwd=repo,
            env=env,
            expect_rc=None,
            label="R8 merge conflict for continue",
        )
        merge_file.write_text("line1\nresolved-both\nline3\n", encoding="utf-8")
        self.run_arks(suite="R8", level="D2", personality="git", argv=["add", "pack_a_merge.txt"], cwd=repo, label="R8 stage resolved merge")
        r_cont = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["merge", "--continue"],
            cwd=repo,
            env=env,
            label="R8 merge --continue",
        )
        parents_out = self._exec_measured(["git", "show", "-s", "--format=%P", "HEAD"], cwd=repo)[1].strip().split()
        cont_ok = r_cont["ok"] and len(parents_out) == 2
        if r_cont["ok"] and not cont_ok:
            self.record_friction(
                suite="R8",
                level="D2",
                severity="P1",
                title="R8 merge --continue did not produce a 2-parent merge commit",
                argv=["merge", "--continue"],
                detail=f"parents={parents_out}",
            )
        checks.append(cont_ok)

        # 4. rerere recorded-resolution replay on fresh branch at pre_merge_oid
        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["switch", "-c", "pack-a-rerere", pre_merge_oid],
            cwd=repo,
            env=env,
            label="R8 switch -c pack-a-rerere",
        )
        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["merge", "pack-a-side"],
            cwd=repo,
            env=env,
            expect_rc=None,
            label="R8 merge for rerere replay",
        )
        rerere_text = merge_file.read_text(encoding="utf-8", errors="ignore") if merge_file.is_file() else ""
        if "resolved-both" not in rerere_text or "<<<<<<<" in rerere_text:
            # Try explicit `arks rerere` if merge did not auto-invoke rerere
            self.run_arks(
                suite="R8",
                level="D2",
                personality="git",
                argv=["rerere"],
                cwd=repo,
                env=env,
                expect_rc=None,
                label="R8 explicit rerere",
            )
            rerere_text = merge_file.read_text(encoding="utf-8", errors="ignore") if merge_file.is_file() else ""
        rerere_ok = "resolved-both" in rerere_text and "<<<<<<<" not in rerere_text
        if not rerere_ok:
            self.record_friction(
                suite="R8",
                level="D2",
                severity="P2",
                title="R8 rerere failed to replay recorded conflict resolution",
                argv=["merge", "pack-a-side"],
                detail=f"content after merge+rerere={rerere_text[:250]}",
            )
        checks.append(rerere_ok)
        # Clean up conflict state regardless of rerere result
        self.run_arks(suite="R8", level="D2", personality="git", argv=["merge", "--abort"], cwd=repo, env=env, expect_rc=None, label="R8 abort rerere merge")
        self._exec_measured(["git", "reset", "--hard", "HEAD"], cwd=repo)

        # 5. format-patch -> am & apply --check --3way
        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["switch", "-c", "pack-a-patch-src", base_seed_oid],
            cwd=repo,
            label="R8 switch -c pack-a-patch-src",
        )
        patch_file = repo / "pack_a_patch.txt"
        patch_file.write_text("alpha\nbeta\n", encoding="utf-8")
        self.run_arks(suite="R8", level="D2", personality="git", argv=["add", "pack_a_patch.txt"], cwd=repo, label="R8 add patch 1")
        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["commit", "-m", "feat(pack-a): patch commit one"],
            cwd=repo,
            env=env,
            label="R8 commit patch 1",
        )
        patch_file.write_text("alpha\nbeta-patched\n", encoding="utf-8")
        self.run_arks(suite="R8", level="D2", personality="git", argv=["add", "pack_a_patch.txt"], cwd=repo, label="R8 add patch 2")
        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["commit", "-m", "feat(pack-a): patch commit two"],
            cwd=repo,
            env=env,
            label="R8 commit patch 2",
        )

        patch_dir = self.tmp_root / "r8-patches"
        patch_dir.mkdir(parents=True, exist_ok=True)
        r_fp = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["format-patch", "-2", "-o", str(patch_dir)],
            cwd=repo,
            env=env,
            label="R8 format-patch -2",
        )
        patches = sorted(patch_dir.glob("*.patch"))
        fp_ok = r_fp["ok"] and len(patches) == 2
        if r_fp["ok"] and not fp_ok:
            self.record_friction(
                suite="R8",
                level="D2",
                severity="P1",
                title="R8 format-patch -2 did not emit 2 patch files",
                argv=["format-patch", "-2", "-o", "<tmp>/r8-patches"],
                detail=f"found={len(patches)} stdout={r_fp['stdout'][:200]}",
            )
        checks.append(fp_ok)

        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["switch", "-c", "pack-a-am-target", base_seed_oid],
            cwd=repo,
            label="R8 switch -c pack-a-am-target",
        )
        am_ok = False
        if len(patches) == 2:
            r_am = self.run_arks(
                suite="R8",
                level="D2",
                personality="git",
                argv=["am", str(patches[0]), str(patches[1])],
                cwd=repo,
                env=env,
                label="R8 am 2 patches",
            )
            am_ok = (
                r_am["ok"]
                and patch_file.is_file()
                and patch_file.read_text(encoding="utf-8", errors="ignore") == "alpha\nbeta-patched\n"
            )
            if r_am["ok"] and not am_ok:
                self.record_friction(
                    suite="R8",
                    level="D2",
                    severity="P1",
                    title="R8 am exited 0 but did not apply expected patch content",
                    argv=["am", "<patch1>", "<patch2>"],
                    detail=f"exists={patch_file.is_file()}",
                )
            if not r_am["ok"]:
                self.run_arks(suite="R8", level="D2", personality="git", argv=["am", "--abort"], cwd=repo, env=env, expect_rc=None, label="R8 am --abort cleanup")
        checks.append(am_ok)

        self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["switch", "-c", "pack-a-apply-target", base_seed_oid],
            cwd=repo,
            label="R8 switch -c pack-a-apply-target",
        )
        apply_ok = False
        if patches:
            r_chk = self.run_arks(
                suite="R8",
                level="D2",
                personality="git",
                argv=["apply", "--check", "--3way", str(patches[0])],
                cwd=repo,
                label="R8 apply --check --3way",
            )
            r_app = self.run_arks(
                suite="R8",
                level="D2",
                personality="git",
                argv=["apply", "--3way", str(patches[0])],
                cwd=repo,
                label="R8 apply --3way",
            )
            apply_ok = (
                r_chk["ok"]
                and r_app["ok"]
                and patch_file.is_file()
                and patch_file.read_text(encoding="utf-8", errors="ignore") == "alpha\nbeta\n"
            )
            if r_chk["ok"] and r_app["ok"] and not apply_ok:
                self.record_friction(
                    suite="R8",
                    level="D2",
                    severity="P1",
                    title="R8 apply --3way exited 0 without materializing expected file",
                    argv=["apply", "--3way", "<patch1>"],
                    detail=f"exists={patch_file.is_file()}",
                )
        checks.append(apply_ok)
        self.run_arks(suite="R8", level="D2", personality="git", argv=["reset", "--hard", "HEAD"], cwd=repo, label="R8 reset after apply")
        if patch_file.exists():
            patch_file.unlink()

        # 6. cherry-pick -x and cherry-pick --no-commit
        r_cpx = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["cherry-pick", "-x", "pack-a-patch-src~1"],
            cwd=repo,
            env=env,
            label="R8 cherry-pick -x",
        )
        cp_msg = self._exec_measured(["git", "show", "-s", "--format=%B", "HEAD"], cwd=repo)[1]
        cpx_ok = r_cpx["ok"] and "cherry picked from commit" in cp_msg
        if r_cpx["ok"] and not cpx_ok:
            self.record_friction(
                suite="R8",
                level="D2",
                severity="P1",
                title="R8 cherry-pick -x did not append cherry-picked-from trailer",
                argv=["cherry-pick", "-x", "pack-a-patch-src~1"],
                detail=cp_msg.strip()[:300],
            )
        checks.append(cpx_ok)

        head_before_nc = self._exec_measured(["git", "rev-parse", "HEAD"], cwd=repo)[1].strip()
        r_cpnc = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["cherry-pick", "--no-commit", "pack-a-patch-src"],
            cwd=repo,
            env=env,
            label="R8 cherry-pick --no-commit",
        )
        head_after_nc = self._exec_measured(["git", "rev-parse", "HEAD"], cwd=repo)[1].strip()
        staged_after_nc = self._exec_measured(["git", "diff", "--cached", "--name-only"], cwd=repo)[1].strip()
        cpnc_ok = r_cpnc["ok"] and head_before_nc == head_after_nc and "pack_a_patch.txt" in staged_after_nc
        if r_cpnc["ok"] and not cpnc_ok:
            self.record_friction(
                suite="R8",
                level="D2",
                severity="P1",
                title="R8 cherry-pick --no-commit committed or failed to stage changes",
                argv=["cherry-pick", "--no-commit", "pack-a-patch-src"],
                detail=f"same_head={head_before_nc == head_after_nc} staged={staged_after_nc!r}",
            )
        checks.append(cpnc_ok)
        self.run_arks(suite="R8", level="D2", personality="git", argv=["reset", "--hard", "HEAD"], cwd=repo, label="R8 reset after cherry-pick -n")

        # 7. restore --staged, restore worktree, and restore --source=<ref>
        merge_file.write_text("line1\ntemp-dirty\nline3\n", encoding="utf-8")
        self.run_arks(suite="R8", level="D2", personality="git", argv=["add", "pack_a_merge.txt"], cwd=repo, label="R8 stage dirty for restore")
        r_rs = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["restore", "--staged", "pack_a_merge.txt"],
            cwd=repo,
            label="R8 restore --staged",
        )
        staged_empty = self._exec_measured(["git", "diff", "--cached", "--name-only"], cwd=repo)[1].strip() == ""
        rs_ok = r_rs["ok"] and staged_empty and "temp-dirty" in merge_file.read_text(encoding="utf-8", errors="ignore")
        if r_rs["ok"] and not rs_ok:
            self.record_friction(
                suite="R8",
                level="D2",
                severity="P1",
                title="R8 restore --staged failed to unstage while preserving worktree",
                argv=["restore", "--staged", "pack_a_merge.txt"],
                detail=f"staged_empty={staged_empty}",
            )
        checks.append(rs_ok)

        r_rw = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["restore", "pack_a_merge.txt"],
            cwd=repo,
            label="R8 restore worktree",
        )
        rw_ok = r_rw["ok"] and "shared" in merge_file.read_text(encoding="utf-8", errors="ignore")
        checks.append(rw_ok)

        r_rsrc = self.run_arks(
            suite="R8",
            level="D2",
            personality="git",
            argv=["restore", "--source=pack-a-side", "--", "pack_a_merge.txt"],
            cwd=repo,
            label="R8 restore --source=pack-a-side",
        )
        rsrc_ok = r_rsrc["ok"] and "side-change" in merge_file.read_text(encoding="utf-8", errors="ignore")
        if r_rsrc["ok"] and not rsrc_ok:
            self.record_friction(
                suite="R8",
                level="D2",
                severity="P1",
                title="R8 restore --source did not restore file from target ref",
                argv=["restore", "--source=pack-a-side", "--", "pack_a_merge.txt"],
                detail=merge_file.read_text(encoding="utf-8", errors="ignore")[:200],
            )
        checks.append(rsrc_ok)
        self.run_arks(suite="R8", level="D2", personality="git", argv=["reset", "--hard", "HEAD"], cwd=repo, label="R8 final reset")

        checks.append(self.run_fsck_oracle("R8", repo, "R8 merge/rerere/patch/restore"))
        return {"passed": sum(checks), "total": len(checks)}

    # --- R9: Pack A — Bisect, Bundle, Archive, Notes, Graph/Follow Log, Word-Diff & Clean (D1/D2) ---
    def suite_r9(self) -> dict[str, Any]:
        repo = self.make_isolated_clone("r9-pack-a-history")
        checks: list[bool] = []
        env = self._owner_env()

        # 1. Automated bisect start/good/bad/run + bisect reset
        self.run_arks(suite="R9", level="D2", personality="git", argv=["switch", "-c", "pack-a-bisect"], cwd=repo, label="R9 switch -c pack-a-bisect")
        bfile = repo / "bisect_val.txt"
        oids: list[str] = []
        for idx in range(6):
            bfile.write_text(f"ok step {idx}\n" if idx < 3 else f"broken step {idx}\n", encoding="utf-8")
            self.run_arks(suite="R9", level="D2", personality="git", argv=["add", "bisect_val.txt"], cwd=repo, label=f"R9 add bisect c{idx}")
            self.run_arks(
                suite="R9",
                level="D2",
                personality="git",
                argv=["commit", "-m", f"chore(bisect): step {idx}"],
                cwd=repo,
                env=env,
                label=f"R9 commit bisect c{idx}",
            )
            oids.append(self._exec_measured(["git", "rev-parse", "HEAD"], cwd=repo)[1].strip())
        first_bad_oid = oids[3]

        r_bs = self.run_arks(
            suite="R9",
            level="D2",
            personality="git",
            argv=["bisect", "start", "HEAD", oids[0]],
            cwd=repo,
            label="R9 bisect start HEAD <good>",
        )
        r_br = self.run_arks(
            suite="R9",
            level="D2",
            personality="git",
            argv=["bisect", "run", "sh", "-c", 'grep -q "^ok " bisect_val.txt'],
            cwd=repo,
            label="R9 bisect run",
        )
        bisect_found = r_bs["ok"] and r_br["ok"] and first_bad_oid[:8] in (r_br["stdout"] + r_br["stderr"])
        if r_bs["ok"] and r_br["ok"] and not bisect_found:
            self.record_friction(
                suite="R9",
                level="D2",
                severity="P1",
                title="R9 bisect run did not identify first bad commit",
                argv=["bisect", "run", "sh", "-c", 'grep -q "^ok " bisect_val.txt'],
                detail=f"expected={first_bad_oid[:12]} out={(r_br['stdout'] + r_br['stderr']).strip()[:300]}",
            )
        checks.append(bisect_found)

        r_breset = self.run_arks(
            suite="R9",
            level="D2",
            personality="git",
            argv=["bisect", "reset"],
            cwd=repo,
            label="R9 bisect reset",
        )
        branch_after = self._exec_measured(["git", "rev-parse", "--abbrev-ref", "HEAD"], cwd=repo)[1].strip()
        breset_ok = r_breset["ok"] and branch_after == "pack-a-bisect"
        if r_breset["ok"] and not breset_ok:
            self.record_friction(
                suite="R9",
                level="D2",
                severity="P1",
                title="R9 bisect reset did not return to original branch",
                argv=["bisect", "reset"],
                detail=f"branch_after={branch_after!r}",
            )
        checks.append(breset_ok)

        # 2. bundle create / verify (arks + stock git) / unbundle
        bundle_path = self.tmp_root / "r9-pack-a.bundle"
        r_bc = self.run_arks(
            suite="R9",
            level="D2",
            personality="git",
            argv=["bundle", "create", str(bundle_path), f"{oids[0]}..pack-a-bisect"],
            cwd=repo,
            label="R9 bundle create",
        )
        checks.append(r_bc["ok"] and bundle_path.is_file())

        r_bv = self.run_arks(
            suite="R9",
            level="D1",
            personality="git",
            argv=["bundle", "verify", str(bundle_path)],
            cwd=repo,
            label="R9 bundle verify (arks)",
        )
        git_bv_rc, _, git_bv_err, _, _ = self._exec_measured(["git", "bundle", "verify", str(bundle_path)], cwd=repo)
        bv_ok = r_bv["ok"] and git_bv_rc == 0
        if r_bv["ok"] and git_bv_rc != 0:
            self.record_friction(
                suite="R9",
                level="D2",
                severity="P0",
                title="R9 arks bundle create failed stock git bundle verify",
                argv=["bundle", "verify", "<tmp>/r9-pack-a.bundle"],
                detail=git_bv_err.strip()[:300],
            )
        checks.append(bv_ok)

        # Unbundle into a second clone rolled back to oids[0]
        unb_repo = self.tmp_root / "r9-unbundle-target"
        self._exec_measured(["git", "clone", "--no-hardlinks", str(repo), str(unb_repo)], cwd=self.tmp_root)
        self._exec_measured(["git", "checkout", "-B", "pack-a-bisect", oids[0]], cwd=unb_repo)
        r_bu = self.run_arks(
            suite="R9",
            level="D2",
            personality="git",
            argv=["bundle", "unbundle", str(bundle_path)],
            cwd=unb_repo,
            label="R9 bundle unbundle",
        )
        checks.append(r_bu["ok"] and oids[-1][:12] in r_bu["stdout"])
        checks.append(self.run_fsck_oracle("R9", unb_repo, "R9 unbundled target repo"))

        # 3. archive --format=tar.gz
        archive_path = self.tmp_root / "r9-pack-a.tar.gz"
        r_arc = self.run_arks(
            suite="R9",
            level="D1",
            personality="git",
            argv=["archive", "--format=tar.gz", "--prefix=arks-pack-a/", "-o", str(archive_path), "HEAD"],
            cwd=repo,
            label="R9 archive --format=tar.gz",
        )
        arc_ok = False
        if r_arc["ok"] and archive_path.is_file():
            try:
                with tarfile.open(archive_path, "r:gz") as tf:
                    names = set(tf.getnames())
                arc_ok = "arks-pack-a/Cargo.toml" in names and "arks-pack-a/bisect_val.txt" in names
            except Exception as exc:
                self.record_friction(
                    suite="R9",
                    level="D1",
                    severity="P1",
                    title="R9 archive --format=tar.gz produced unreadable tar.gz",
                    argv=["archive", "--format=tar.gz", "--prefix=arks-pack-a/", "-o", "<tmp>", "HEAD"],
                    detail=str(exc),
                )
        if r_arc["ok"] and not arc_ok and archive_path.is_file():
            self.record_friction(
                suite="R9",
                level="D1",
                severity="P1",
                title="R9 archive --format=tar.gz missing expected prefixed entries",
                argv=["archive", "--format=tar.gz", "--prefix=arks-pack-a/", "-o", "<tmp>", "HEAD"],
                detail="missing arks-pack-a/Cargo.toml or arks-pack-a/bisect_val.txt",
            )
        checks.append(arc_ok)

        # 4. notes add / show / list (oracle compared against stock git)
        checks.append(
            self.run_arks(
                suite="R9",
                level="D2",
                personality="git",
                argv=["notes", "add", "-m", "cycle-2 dogfood note", "HEAD"],
                cwd=repo,
                env=env,
                label="R9 notes add",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R9",
                level="D1",
                personality="git",
                argv=["notes", "show", "HEAD"],
                cwd=repo,
                oracle_argv=["notes", "show", "HEAD"],
                compare_stdout=True,
                label="R9 notes show HEAD",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R9",
                level="D1",
                personality="git",
                argv=["notes", "list"],
                cwd=repo,
                oracle_argv=["notes", "list"],
                compare_stdout=True,
                label="R9 notes list",
            )["ok"]
        )

        # 5. mv + log --follow --oneline + log --graph --oneline + log --stat
        orig = repo / "rename_orig.txt"
        moved = repo / "rename_moved.txt"
        orig.write_text("line one\nline two\nline three\nline four\n", encoding="utf-8")
        self.run_arks(suite="R9", level="D2", personality="git", argv=["add", "rename_orig.txt"], cwd=repo, label="R9 add rename_orig")
        self.run_arks(suite="R9", level="D2", personality="git", argv=["commit", "-m", "feat(r9): add rename_orig"], cwd=repo, env=env, label="R9 commit rename_orig")
        self.run_arks(suite="R9", level="D2", personality="git", argv=["mv", "rename_orig.txt", "rename_moved.txt"], cwd=repo, label="R9 mv rename_orig")
        self.run_arks(suite="R9", level="D2", personality="git", argv=["commit", "-m", "refactor(r9): rename to rename_moved"], cwd=repo, env=env, label="R9 commit mv")
        moved.write_text("line one\nline TWO edited\nline three\nline four\n", encoding="utf-8")
        self.run_arks(suite="R9", level="D2", personality="git", argv=["add", "rename_moved.txt"], cwd=repo, label="R9 add edited moved")
        self.run_arks(suite="R9", level="D2", personality="git", argv=["commit", "-m", "fix(r9): edit rename_moved"], cwd=repo, env=env, label="R9 commit edited moved")

        r_follow = self.run_arks(
            suite="R9",
            level="D1",
            personality="git",
            argv=["log", "--follow", "--oneline", "--", "rename_moved.txt"],
            cwd=repo,
            oracle_argv=["log", "--follow", "--oneline", "--", "rename_moved.txt"],
            compare_stdout=True,
            label="R9 log --follow --oneline across rename",
        )
        checks.append(r_follow["ok"])

        r_graph = self.run_arks(
            suite="R9",
            level="D1",
            personality="git",
            argv=["log", "--graph", "--oneline", "-n", "6"],
            cwd=repo,
            label="R9 log --graph --oneline -n 6",
        )
        checks.append(r_graph["ok"] and "*" in r_graph["stdout"])

        # 6. diff --numstat (oracle-compared) and diff --word-diff
        checks.append(
            self.run_arks(
                suite="R9",
                level="D1",
                personality="git",
                argv=["diff", "--numstat", "HEAD~1", "HEAD"],
                cwd=repo,
                oracle_argv=["diff", "--numstat", "HEAD~1", "HEAD"],
                compare_stdout=True,
                label="R9 diff --numstat HEAD~1 HEAD",
            )["ok"]
        )
        r_wd = self.run_arks(
            suite="R9",
            level="D1",
            personality="git",
            argv=["diff", "--word-diff", "HEAD~1", "HEAD"],
            cwd=repo,
            label="R9 diff --word-diff HEAD~1 HEAD",
        )
        wd_ok = r_wd["ok"] and ("[-" in r_wd["stdout"] or "{+" in r_wd["stdout"])
        if r_wd["ok"] and not wd_ok:
            self.record_friction(
                suite="R9",
                level="D1",
                severity="P2",
                title="R9 diff --word-diff did not emit inline word-diff markers",
                argv=["diff", "--word-diff", "HEAD~1", "HEAD"],
                detail=r_wd["stdout"][:300],
            )
        checks.append(wd_ok)

        # 7. clean -fdxn (dry-run) and clean -fd
        junk_file = repo / "untracked_junk.tmp"
        junk_dir = repo / "untracked_dir"
        junk_dir.mkdir(exist_ok=True)
        junk_file.write_text("junk\n", encoding="utf-8")
        (junk_dir / "nested.txt").write_text("nested\n", encoding="utf-8")

        r_cn = self.run_arks(
            suite="R9",
            level="D1",
            personality="git",
            argv=["clean", "-fdxn"],
            cwd=repo,
            label="R9 clean -fdxn dry-run",
        )
        cn_ok = r_cn["ok"] and junk_file.exists() and junk_dir.exists() and "untracked_junk.tmp" in r_cn["stdout"]
        if r_cn["ok"] and not cn_ok:
            self.record_friction(
                suite="R9",
                level="D1",
                severity="P1",
                title="R9 clean -fdxn dry-run removed files or missed untracked path",
                argv=["clean", "-fdxn"],
                detail=f"file={junk_file.exists()} dir={junk_dir.exists()} out={r_cn['stdout'][:250]}",
            )
        checks.append(cn_ok)

        r_cd = self.run_arks(
            suite="R9",
            level="D2",
            personality="git",
            argv=["clean", "-fd"],
            cwd=repo,
            label="R9 clean -fd",
        )
        cd_ok = r_cd["ok"] and not junk_file.exists() and not junk_dir.exists()
        if r_cd["ok"] and not cd_ok:
            self.record_friction(
                suite="R9",
                level="D2",
                severity="P1",
                title="R9 clean -fd failed to remove untracked file or directory",
                argv=["clean", "-fd"],
                detail=f"file_remains={junk_file.exists()} dir_remains={junk_dir.exists()}",
            )
        checks.append(cd_ok)

        checks.append(self.run_fsck_oracle("R9", repo, "R9 bisect/bundle/notes/log/clean"))
        return {"passed": sum(checks), "total": len(checks)}

    # ------------------------------------------------------------------
    # R10 — Pack B: Submodules, Sparse-Checkout (Cone), Partial Clone & Native LFS
    # ------------------------------------------------------------------
    def suite_r10(self) -> dict[str, Any]:
        checks: list[bool] = []
        env = {
            "GIT_AUTHOR_NAME": "Dogfood Maintainer",
            "GIT_AUTHOR_EMAIL": "dogfood@example.com",
            "GIT_COMMITTER_NAME": "Dogfood Maintainer",
            "GIT_COMMITTER_EMAIL": "dogfood@example.com",
        }

        # --- Part 1: Submodules (add / status / foreach / update --init) ---
        sub_src = self.tmp_root / "r10-sub-src"
        super_repo = self.tmp_root / "r10-super"
        super_clone = self.tmp_root / "r10-super-clone"
        sub_src.mkdir(parents=True, exist_ok=True)
        super_repo.mkdir(parents=True, exist_ok=True)

        self.run_arks(suite="R10", level="D2", personality="git", argv=["init", "-b", "main"], cwd=sub_src, label="R10 init sub_src")
        (sub_src / "lib.txt").write_text("sub v1\n", encoding="utf-8")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["add", "lib.txt"], cwd=sub_src, label="R10 add sub v1")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["commit", "-m", "feat(sub): initial lib"], cwd=sub_src, env=env, label="R10 commit sub v1")
        (sub_src / "lib.txt").write_text("sub v2\n", encoding="utf-8")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["add", "lib.txt"], cwd=sub_src, label="R10 add sub v2")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["commit", "-m", "feat(sub): bump lib v2"], cwd=sub_src, env=env, label="R10 commit sub v2")

        self.run_arks(suite="R10", level="D2", personality="git", argv=["init", "-b", "main"], cwd=super_repo, label="R10 init super")
        (super_repo / "README.md").write_text("superproject\n", encoding="utf-8")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["add", "README.md"], cwd=super_repo, label="R10 add super readme")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["commit", "-m", "chore(super): init"], cwd=super_repo, env=env, label="R10 commit super init")

        r_sub_add = self.run_arks(
            suite="R10",
            level="D2",
            personality="git",
            argv=["-c", "protocol.file.allow=always", "submodule", "add", str(sub_src), "libs/sub"],
            cwd=super_repo,
            env=env,
            label="R10 submodule add",
        )
        sub_add_ok = r_sub_add["ok"] and (super_repo / ".gitmodules").is_file() and (super_repo / "libs" / "sub" / "lib.txt").is_file()
        if r_sub_add["ok"] and not sub_add_ok:
            self.record_friction(
                suite="R10",
                level="D2",
                severity="P1",
                title="R10 submodule add did not materialize .gitmodules or libs/sub/lib.txt",
                argv=["-c", "protocol.file.allow=always", "submodule", "add", "<sub_src>", "libs/sub"],
                detail=f"gitmodules={(super_repo / '.gitmodules').is_file()} lib={(super_repo / 'libs' / 'sub' / 'lib.txt').is_file()}",
            )
        checks.append(sub_add_ok)

        if sub_add_ok:
            self.run_arks(
                suite="R10",
                level="D2",
                personality="git",
                argv=["commit", "-m", "feat(super): add libs/sub submodule"],
                cwd=super_repo,
                env=env,
                label="R10 commit submodule",
            )

        r_sub_st = self.run_arks(
            suite="R10",
            level="D1",
            personality="git",
            argv=["submodule", "status"],
            cwd=super_repo,
            label="R10 submodule status",
        )
        sub_st_ok = r_sub_st["ok"] and "libs/sub" in r_sub_st["stdout"]
        if r_sub_st["ok"] and not sub_st_ok:
            self.record_friction(
                suite="R10",
                level="D1",
                severity="P1",
                title="R10 submodule status missing libs/sub entry",
                argv=["submodule", "status"],
                detail=f"stdout={r_sub_st['stdout'][:250]}",
            )
        checks.append(sub_st_ok)

        r_sub_fe = self.run_arks(
            suite="R10",
            level="D1",
            personality="git",
            argv=["submodule", "foreach", "echo sub=$sm_path"],
            cwd=super_repo,
            label="R10 submodule foreach",
        )
        sub_fe_ok = r_sub_fe["ok"] and "sub=libs/sub" in r_sub_fe["stdout"]
        if r_sub_fe["ok"] and not sub_fe_ok:
            self.record_friction(
                suite="R10",
                level="D1",
                severity="P1",
                title="R10 submodule foreach did not emit sub=libs/sub",
                argv=["submodule", "foreach", "echo sub=$sm_path"],
                detail=f"stdout={r_sub_fe['stdout'][:250]}",
            )
        checks.append(sub_fe_ok)

        r_sub_cl = self.run_arks(
            suite="R10",
            level="D2",
            personality="git",
            argv=["clone", str(super_repo), str(super_clone)],
            cwd=self.tmp_root,
            label="R10 clone superproject",
        )
        sub_upd_ok = False
        if r_sub_cl["ok"]:
            r_sub_up = self.run_arks(
                suite="R10",
                level="D2",
                personality="git",
                argv=["-c", "protocol.file.allow=always", "submodule", "update", "--init"],
                cwd=super_clone,
                env=env,
                label="R10 submodule update --init",
            )
            lib_path = super_clone / "libs" / "sub" / "lib.txt"
            sub_upd_ok = r_sub_up["ok"] and lib_path.is_file() and lib_path.read_text(encoding="utf-8").strip() == "sub v2"
            if r_sub_up["ok"] and not sub_upd_ok:
                self.record_friction(
                    suite="R10",
                    level="D2",
                    severity="P1",
                    title="R10 submodule update --init did not populate libs/sub/lib.txt",
                    argv=["-c", "protocol.file.allow=always", "submodule", "update", "--init"],
                    detail=f"exists={lib_path.is_file()}",
                )
        checks.append(sub_upd_ok)
        checks.append(self.run_fsck_oracle("R10", super_repo, "R10 superproject with submodule"))

        # --- Part 2: Sparse-Checkout (Cone Mode: init / set / add / list / disable) ---
        mono = self.tmp_root / "r10-mono"
        sparse_wt = self.tmp_root / "r10-sparse"
        mono.mkdir(parents=True, exist_ok=True)
        self.run_arks(suite="R10", level="D2", personality="git", argv=["init", "-b", "main"], cwd=mono, label="R10 init mono")
        for rel, content in [
            ("README.md", "monorepo root\n"),
            ("apps/web/index.txt", "web app\n"),
            ("apps/api/server.txt", "api server\n"),
            ("libs/core/core.txt", "core lib\n"),
            ("docs/guide.md", "guide\n"),
        ]:
            p = mono / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding="utf-8")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["add", "."], cwd=mono, label="R10 add mono files")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["commit", "-m", "feat(mono): seed tree"], cwd=mono, env=env, label="R10 commit mono")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["clone", str(mono), str(sparse_wt)], cwd=self.tmp_root, label="R10 clone mono")

        r_sp_init = self.run_arks(
            suite="R10",
            level="D2",
            personality="git",
            argv=["sparse-checkout", "init", "--cone"],
            cwd=sparse_wt,
            label="R10 sparse-checkout init --cone",
        )
        sp_init_ok = (
            r_sp_init["ok"]
            and (sparse_wt / "README.md").is_file()
            and not (sparse_wt / "apps" / "web" / "index.txt").exists()
            and not (sparse_wt / "libs" / "core" / "core.txt").exists()
        )
        if r_sp_init["ok"] and not sp_init_ok:
            self.record_friction(
                suite="R10",
                level="D2",
                severity="P1",
                title="R10 sparse-checkout init --cone worktree mismatch",
                argv=["sparse-checkout", "init", "--cone"],
                detail=f"readme={(sparse_wt / 'README.md').is_file()} web={(sparse_wt / 'apps/web/index.txt').exists()} core={(sparse_wt / 'libs/core/core.txt').exists()}",
            )
        checks.append(sp_init_ok)

        r_sp_set = self.run_arks(
            suite="R10",
            level="D2",
            personality="git",
            argv=["sparse-checkout", "set", "apps/web"],
            cwd=sparse_wt,
            label="R10 sparse-checkout set apps/web",
        )
        sp_set_ok = (
            r_sp_set["ok"]
            and (sparse_wt / "apps" / "web" / "index.txt").is_file()
            and not (sparse_wt / "apps" / "api" / "server.txt").exists()
            and not (sparse_wt / "libs" / "core" / "core.txt").exists()
        )
        if r_sp_set["ok"] and not sp_set_ok:
            self.record_friction(
                suite="R10",
                level="D2",
                severity="P1",
                title="R10 sparse-checkout set apps/web worktree mismatch",
                argv=["sparse-checkout", "set", "apps/web"],
                detail=f"web={(sparse_wt / 'apps/web/index.txt').is_file()} api={(sparse_wt / 'apps/api/server.txt').exists()}",
            )
        checks.append(sp_set_ok)

        r_sp_add = self.run_arks(
            suite="R10",
            level="D2",
            personality="git",
            argv=["sparse-checkout", "add", "libs/core"],
            cwd=sparse_wt,
            label="R10 sparse-checkout add libs/core",
        )
        r_sp_list = self.run_arks(
            suite="R10",
            level="D1",
            personality="git",
            argv=["sparse-checkout", "list"],
            cwd=sparse_wt,
            label="R10 sparse-checkout list",
        )
        sp_add_ok = (
            r_sp_add["ok"]
            and r_sp_list["ok"]
            and (sparse_wt / "apps" / "web" / "index.txt").is_file()
            and (sparse_wt / "libs" / "core" / "core.txt").is_file()
            and "apps/web" in r_sp_list["stdout"]
            and "libs/core" in r_sp_list["stdout"]
        )
        if r_sp_add["ok"] and r_sp_list["ok"] and not sp_add_ok:
            self.record_friction(
                suite="R10",
                level="D2",
                severity="P1",
                title="R10 sparse-checkout add/list mismatch",
                argv=["sparse-checkout", "add", "libs/core"],
                detail=f"list={r_sp_list['stdout'][:250]}",
            )
        checks.append(sp_add_ok)

        r_sp_dis = self.run_arks(
            suite="R10",
            level="D2",
            personality="git",
            argv=["sparse-checkout", "disable"],
            cwd=sparse_wt,
            label="R10 sparse-checkout disable",
        )
        sp_dis_ok = (
            r_sp_dis["ok"]
            and (sparse_wt / "apps" / "api" / "server.txt").is_file()
            and (sparse_wt / "docs" / "guide.md").is_file()
        )
        if r_sp_dis["ok"] and not sp_dis_ok:
            self.record_friction(
                suite="R10",
                level="D2",
                severity="P1",
                title="R10 sparse-checkout disable did not restore full worktree",
                argv=["sparse-checkout", "disable"],
                detail=f"api={(sparse_wt / 'apps/api/server.txt').is_file()} docs={(sparse_wt / 'docs/guide.md').is_file()}",
            )
        checks.append(sp_dis_ok)
        checks.append(self.run_fsck_oracle("R10", sparse_wt, "R10 sparse-checkout cone roundtrip"))

        # --- Part 3 & 4: Partial Clone (--filter=blob:none, --filter=tree:0) & Native LFS via arks serve-http ---
        bare_http = self.tmp_root / "r10-http.git"
        self.run_arks(
            suite="R10",
            level="D3",
            personality="git",
            argv=["clone", "--bare", str(mono), str(bare_http)],
            cwd=self.tmp_root,
            label="R10 bare mirror for partial clone and LFS",
        )
        self.run_arks(
            suite="R10",
            level="D3",
            personality="git",
            argv=["config", "uploadpack.allowFilter", "true"],
            cwd=bare_http,
            label="R10 enable uploadpack.allowFilter on bare repo",
        )
        port = free_port()
        listen = f"127.0.0.1:{port}"
        srv_err = self.tmp_root / "r10-serve-http.err"
        srv_proc = subprocess.Popen(
            [str(self.arks_bin), "serve-http", "--listen", listen, str(bare_http)],
            cwd=str(self.tmp_root),
            stdout=subprocess.DEVNULL,
            stderr=open(srv_err, "w", encoding="utf-8"),
            text=True,
        )
        self._bg_procs.append(srv_proc)
        if not wait_port(port, timeout_s=10.0):
            self.record_friction(
                suite="R10",
                level="D3",
                severity="P1",
                title="R10 arks serve-http failed to listen on loopback port",
                argv=["serve-http", "--listen", listen, "<tmp>/r10-http.git"],
                detail=srv_err.read_text(encoding="utf-8", errors="ignore")[:300],
                personality="arks",
            )
            return {"passed": sum(checks), "total": len(checks) + 1}

        http_url = f"http://{listen}/r10-http.git"
        lfs_endpoint = f"http://{listen}/r10-http.git/info/lfs"
        partial_blob = self.tmp_root / "r10-partial-blob"
        partial_tree = self.tmp_root / "r10-partial-tree"

        r_pb = self.run_arks(
            suite="R10",
            level="D3",
            personality="git",
            argv=["clone", "--filter=blob:none", http_url, str(partial_blob)],
            cwd=self.tmp_root,
            label="R10 partial clone --filter=blob:none",
        )
        pb_cfg = (partial_blob / ".git" / "config").read_text(encoding="utf-8", errors="ignore") if (partial_blob / ".git" / "config").is_file() else ""
        pb_ok = r_pb["ok"] and "blob:none" in pb_cfg.lower() and (partial_blob / "README.md").is_file()
        if r_pb["ok"] and not pb_ok:
            self.record_friction(
                suite="R10",
                level="D3",
                severity="P1",
                title="R10 partial clone --filter=blob:none missing promisor filter config or worktree",
                argv=["clone", "--filter=blob:none", "<http_url>", "<tmp>/r10-partial-blob"],
                detail=f"readme={(partial_blob / 'README.md').is_file()} cfg={pb_cfg[:250]}",
            )
        checks.append(pb_ok)

        r_pt = self.run_arks(
            suite="R10",
            level="D3",
            personality="git",
            argv=["clone", "--filter=tree:0", http_url, str(partial_tree)],
            cwd=self.tmp_root,
            label="R10 partial clone --filter=tree:0",
        )
        pt_cfg = (partial_tree / ".git" / "config").read_text(encoding="utf-8", errors="ignore") if (partial_tree / ".git" / "config").is_file() else ""
        pt_ok = r_pt["ok"] and "tree:0" in pt_cfg.lower() and (partial_tree / "README.md").is_file()
        if r_pt["ok"] and not pt_ok:
            self.record_friction(
                suite="R10",
                level="D3",
                severity="P1",
                title="R10 partial clone --filter=tree:0 missing promisor filter config or worktree",
                argv=["clone", "--filter=tree:0", "<http_url>", "<tmp>/r10-partial-tree"],
                detail=f"readme={(partial_tree / 'README.md').is_file()} cfg={pt_cfg[:250]}",
            )
        checks.append(pt_ok)

        # Native LFS track / commit pointer / push / wipe / pull / ls-files against arks serve-http
        lfs_client = self.tmp_root / "r10-lfs-client"
        lfs_client.mkdir(parents=True, exist_ok=True)
        self.run_arks(suite="R10", level="D2", personality="git", argv=["init", "-b", "main"], cwd=lfs_client, label="R10 init lfs client")
        r_lfs_tr = self.run_arks(
            suite="R10",
            level="D2",
            personality="git",
            argv=["lfs", "track", "*.bin"],
            cwd=lfs_client,
            label="R10 lfs track *.bin",
        )
        payload = b"\x1f\x8b\x08\x00" + bytes(range(124))
        (lfs_client / "artifact.bin").write_bytes(payload)
        self.run_arks(suite="R10", level="D2", personality="git", argv=["add", ".gitattributes", "artifact.bin"], cwd=lfs_client, label="R10 add lfs binary")
        self.run_arks(suite="R10", level="D2", personality="git", argv=["commit", "-m", "feat(r10): add lfs binary"], cwd=lfs_client, env=env, label="R10 commit lfs binary")
        r_lfs_ptr = self.run_arks(
            suite="R10",
            level="D1",
            personality="git",
            argv=["show", "HEAD:artifact.bin"],
            cwd=lfs_client,
            label="R10 show HEAD:artifact.bin LFS pointer",
        )
        lfs_ptr_ok = r_lfs_tr["ok"] and r_lfs_ptr["ok"] and "version https://git-lfs.github.com/spec/v1" in r_lfs_ptr["stdout"] and "oid sha256:" in r_lfs_ptr["stdout"]
        if r_lfs_tr["ok"] and r_lfs_ptr["ok"] and not lfs_ptr_ok:
            self.record_friction(
                suite="R10",
                level="D2",
                severity="P1",
                title="R10 committed LFS object is not a valid Git LFS v1 pointer",
                argv=["show", "HEAD:artifact.bin"],
                detail=f"stdout={r_lfs_ptr['stdout'][:250]}",
            )
        checks.append(lfs_ptr_ok)

        lfs_env = {"ARKS_LFS_ENDPOINT": lfs_endpoint}
        r_lfs_push = self.run_arks(
            suite="R10",
            level="D3",
            personality="git",
            argv=["lfs", "push"],
            cwd=lfs_client,
            env=lfs_env,
            label="R10 lfs push to arks serve-http",
        )
        checks.append(r_lfs_push["ok"])

        # Wipe local .git/lfs cache, replace worktree with pointer text, and lfs pull
        lfs_cache = lfs_client / ".git" / "lfs"
        if lfs_cache.exists():
            shutil.rmtree(lfs_cache)
        if r_lfs_ptr["ok"]:
            (lfs_client / "artifact.bin").write_text(r_lfs_ptr["stdout"], encoding="utf-8")
        r_lfs_pull = self.run_arks(
            suite="R10",
            level="D3",
            personality="git",
            argv=["lfs", "pull"],
            cwd=lfs_client,
            env=lfs_env,
            label="R10 lfs pull from arks serve-http",
        )
        actual_bytes = (lfs_client / "artifact.bin").read_bytes() if (lfs_client / "artifact.bin").is_file() else b""
        lfs_pull_ok = r_lfs_pull["ok"] and actual_bytes == payload
        if r_lfs_pull["ok"] and not lfs_pull_ok:
            self.record_friction(
                suite="R10",
                level="D3",
                severity="P0",
                title="R10 lfs pull binary byte mismatch (corrupted payload)",
                argv=["lfs", "pull"],
                detail=f"expected_len={len(payload)} actual_len={len(actual_bytes)}",
            )
        checks.append(lfs_pull_ok)

        r_lfs_ls = self.run_arks(
            suite="R10",
            level="D1",
            personality="git",
            argv=["lfs", "ls-files"],
            cwd=lfs_client,
            env=lfs_env,
            label="R10 lfs ls-files",
        )
        lfs_ls_ok = r_lfs_ls["ok"] and "artifact.bin" in r_lfs_ls["stdout"]
        if r_lfs_ls["ok"] and not lfs_ls_ok:
            self.record_friction(
                suite="R10",
                level="D1",
                severity="P1",
                title="R10 lfs ls-files missing artifact.bin",
                argv=["lfs", "ls-files"],
                detail=f"stdout={r_lfs_ls['stdout'][:250]}",
            )
        checks.append(lfs_ls_ok)
        checks.append(self.run_fsck_oracle("R10", lfs_client, "R10 LFS client repo"))

        return {"passed": sum(checks), "total": len(checks)}

    # ------------------------------------------------------------------
    # R11 — Pack B: Reftable v1/v2 & refs migrate, SHA-256 Interop, GC/Repack/Commit-Graph/MIDX
    # ------------------------------------------------------------------
    def suite_r11(self) -> dict[str, Any]:
        checks: list[bool] = []
        env = {
            "GIT_AUTHOR_NAME": "Dogfood Maintainer",
            "GIT_AUTHOR_EMAIL": "dogfood@example.com",
            "GIT_COMMITTER_NAME": "Dogfood Maintainer",
            "GIT_COMMITTER_EMAIL": "dogfood@example.com",
        }

        # --- Part 1: Reftable migration, live operations, verification, round-trip back to files ---
        rt_repo = self.tmp_root / "r11-reftable"
        rt_repo.mkdir(parents=True, exist_ok=True)
        self.run_arks(suite="R11", level="D2", personality="git", argv=["init", "-b", "main"], cwd=rt_repo, label="R11 init reftable repo")
        (rt_repo / "rt.txt").write_text("reftable v1\n", encoding="utf-8")
        self.run_arks(suite="R11", level="D2", personality="git", argv=["add", "rt.txt"], cwd=rt_repo, label="R11 add rt v1")
        self.run_arks(suite="R11", level="D2", personality="git", argv=["commit", "-m", "feat(r11): reftable seed"], cwd=rt_repo, env=env, label="R11 commit rt v1")
        self.run_arks(suite="R11", level="D2", personality="git", argv=["branch", "rt-before"], cwd=rt_repo, label="R11 branch rt-before")
        self.run_arks(suite="R11", level="D2", personality="git", argv=["tag", "v0.1-rt"], cwd=rt_repo, label="R11 tag v0.1-rt")

        r_rt_dry = self.run_arks(
            suite="R11",
            level="D1",
            personality="git",
            argv=["refs", "migrate", "--ref-format=reftable", "--no-reflog", "--dry-run"],
            cwd=rt_repo,
            label="R11 refs migrate --ref-format=reftable --dry-run",
        )
        rt_dry_ok = r_rt_dry["ok"] and not (rt_repo / ".git" / "reftable" / "tables.list").exists()
        if r_rt_dry["ok"] and not rt_dry_ok:
            self.record_friction(
                suite="R11",
                level="D1",
                severity="P1",
                title="R11 refs migrate --dry-run mutated .git/reftable",
                argv=["refs", "migrate", "--ref-format=reftable", "--no-reflog", "--dry-run"],
                detail="tables.list created during --dry-run",
            )
        checks.append(rt_dry_ok)

        r_rt_mig = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["refs", "migrate", "--ref-format=reftable", "--no-reflog"],
            cwd=rt_repo,
            label="R11 refs migrate --ref-format=reftable",
        )
        rt_mig_ok = r_rt_mig["ok"] and (rt_repo / ".git" / "reftable" / "tables.list").is_file()
        if r_rt_mig["ok"] and not rt_mig_ok:
            self.record_friction(
                suite="R11",
                level="D2",
                severity="P1",
                title="R11 refs migrate --ref-format=reftable did not create tables.list",
                argv=["refs", "migrate", "--ref-format=reftable", "--no-reflog"],
                detail=f"stdout={r_rt_mig['stdout'][:250]}",
            )
        checks.append(rt_mig_ok)

        r_rt_ver = self.run_arks(
            suite="R11",
            level="D1",
            personality="git",
            argv=["refs", "verify"],
            cwd=rt_repo,
            label="R11 refs verify (reftable)",
        )
        rt_ver_ok = r_rt_ver["ok"] and "reftable" in (r_rt_ver["stdout"] + r_rt_ver["stderr"]).lower()
        if r_rt_ver["ok"] and not rt_ver_ok:
            self.record_friction(
                suite="R11",
                level="D1",
                severity="P1",
                title="R11 refs verify did not report reftable format",
                argv=["refs", "verify"],
                detail=f"out={(r_rt_ver['stdout'] + r_rt_ver['stderr'])[:250]}",
            )
        checks.append(rt_ver_ok)

        # Live commit + branch + tag on reftable backend
        self.run_arks(suite="R11", level="D2", personality="git", argv=["checkout", "-b", "rt-live"], cwd=rt_repo, label="R11 checkout -b rt-live")
        (rt_repo / "rt.txt").write_text("reftable v2 live\n", encoding="utf-8")
        self.run_arks(suite="R11", level="D2", personality="git", argv=["add", "rt.txt"], cwd=rt_repo, label="R11 add rt v2")
        r_rt_cm = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["commit", "-m", "feat(r11): live commit on reftable"],
            cwd=rt_repo,
            env=env,
            label="R11 commit on reftable",
        )
        r_rt_head = self.run_arks(suite="R11", level="D1", personality="git", argv=["rev-parse", "HEAD"], cwd=rt_repo, label="R11 rev-parse HEAD (reftable)")
        rt_head_sha = r_rt_head["stdout"].strip()
        checks.append(r_rt_cm["ok"] and r_rt_head["ok"] and len(rt_head_sha) == 40)

        # Round-trip back to files backend and verify with stock git oracle + fsck
        r_rt_back = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["refs", "migrate", "--ref-format=files", "--no-reflog"],
            cwd=rt_repo,
            label="R11 refs migrate --ref-format=files round-trip",
        )
        rc_g_rt, out_g_rt, err_g_rt, _, _ = self._exec_measured(
            ["git", "rev-parse", "refs/heads/rt-live"],
            cwd=rt_repo,
        )
        rt_back_ok = (
            r_rt_back["ok"]
            and not (rt_repo / ".git" / "reftable").exists()
            and rc_g_rt == 0
            and out_g_rt.strip() == rt_head_sha
        )
        if r_rt_back["ok"] and not rt_back_ok:
            self.record_friction(
                suite="R11",
                level="D2",
                severity="P1",
                title="R11 reftable -> files round-trip lost ref or diverged from stock git",
                argv=["refs", "migrate", "--ref-format=files", "--no-reflog"],
                detail=f"reftable_exists={(rt_repo / '.git/reftable').exists()} git_rc={rc_g_rt} git_sha={out_g_rt.strip()} arks_sha={rt_head_sha} err={err_g_rt[:200]}",
            )
        checks.append(rt_back_ok)
        checks.append(self.run_fsck_oracle("R11", rt_repo, "R11 reftable -> files roundtrip"))

        # --- Part 2: SHA-256 Repository Interop (arks <-> stock git) ---
        sha256_repo = self.tmp_root / "r11-sha256"
        sha256_repo.mkdir(parents=True, exist_ok=True)
        r_s256_init = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["init", "--object-format=sha256", "-b", "main"],
            cwd=sha256_repo,
            label="R11 init --object-format=sha256",
        )
        s256_cfg = (sha256_repo / ".git" / "config").read_text(encoding="utf-8", errors="ignore") if (sha256_repo / ".git" / "config").is_file() else ""
        s256_init_ok = r_s256_init["ok"] and "sha256" in s256_cfg.lower()
        if r_s256_init["ok"] and not s256_init_ok:
            self.record_friction(
                suite="R11",
                level="D2",
                severity="P1",
                title="R11 init --object-format=sha256 missing objectformat=sha256 in config",
                argv=["init", "--object-format=sha256", "-b", "main"],
                detail=f"cfg={s256_cfg[:250]}",
            )
        checks.append(s256_init_ok)

        (sha256_repo / "sha256_arks.txt").write_text("authored by arks sha256\n", encoding="utf-8")
        self.run_arks(suite="R11", level="D2", personality="git", argv=["add", "sha256_arks.txt"], cwd=sha256_repo, label="R11 add sha256 file")
        r_s256_cm = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["commit", "-m", "feat(r11): sha256 commit from arks"],
            cwd=sha256_repo,
            env=env,
            label="R11 commit sha256",
        )
        r_s256_rp = self.run_arks(
            suite="R11",
            level="D1",
            personality="git",
            argv=["rev-parse", "HEAD"],
            cwd=sha256_repo,
            oracle_argv=["rev-parse", "HEAD"],
            compare_stdout=True,
            label="R11 sha256 rev-parse HEAD oracle match",
        )
        s256_oid = r_s256_rp["stdout"].strip()
        s256_oid_ok = r_s256_cm["ok"] and r_s256_rp["ok"] and len(s256_oid) == 64
        if r_s256_cm["ok"] and r_s256_rp["ok"] and not s256_oid_ok:
            self.record_friction(
                suite="R11",
                level="D1",
                severity="P1",
                title="R11 sha256 rev-parse HEAD is not a 64-hex OID",
                argv=["rev-parse", "HEAD"],
                detail=f"oid={s256_oid!r}",
            )
        checks.append(s256_oid_ok)

        # Reverse interop: stock git writes a SHA-256 commit, arks reads it cleanly
        (sha256_repo / "sha256_git.txt").write_text("authored by stock git sha256\n", encoding="utf-8")
        self._exec_measured(["git", "add", "sha256_git.txt"], cwd=sha256_repo)
        rc_g_s256, _, err_g_s256, _, _ = self._exec_measured(
            ["git", "commit", "-m", "feat(r11): sha256 commit from stock git"],
            cwd=sha256_repo,
            env=env,
        )
        r_s256_show = self.run_arks(
            suite="R11",
            level="D1",
            personality="git",
            argv=["show", "HEAD:sha256_git.txt"],
            cwd=sha256_repo,
            oracle_argv=["show", "HEAD:sha256_git.txt"],
            compare_stdout=True,
            label="R11 arks reads stock git sha256 commit",
        )
        checks.append(rc_g_s256 == 0 and r_s256_show["ok"] and "authored by stock git sha256" in r_s256_show["stdout"])
        checks.append(self.run_fsck_oracle("R11", sha256_repo, "R11 SHA-256 arks<->git interop"))

        # --- Part 3: Repack, Commit-Graph (single + split), Multi-Pack-Index, GC + Stock Git Verifiers ---
        pack_repo = self.tmp_root / "r11-pack"
        pack_repo.mkdir(parents=True, exist_ok=True)
        self.run_arks(suite="R11", level="D2", personality="git", argv=["init", "-b", "main"], cwd=pack_repo, label="R11 init pack repo")
        for idx in range(5):
            (pack_repo / f"p{idx}.txt").write_text(f"pack payload {idx}\n" * 4, encoding="utf-8")
            self.run_arks(suite="R11", level="D2", personality="git", argv=["add", f"p{idx}.txt"], cwd=pack_repo, label=f"R11 add p{idx}")
            self.run_arks(suite="R11", level="D2", personality="git", argv=["commit", "-m", f"feat(r11): pack commit {idx}"], cwd=pack_repo, env=env, label=f"R11 commit p{idx}")

        r_repack = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["repack", "-ad"],
            cwd=pack_repo,
            label="R11 repack -ad",
        )
        packs = list((pack_repo / ".git" / "objects" / "pack").glob("*.pack")) if (pack_repo / ".git" / "objects" / "pack").is_dir() else []
        repack_ok = r_repack["ok"] and len(packs) >= 1
        if r_repack["ok"] and not repack_ok:
            self.record_friction(
                suite="R11",
                level="D2",
                severity="P1",
                title="R11 repack -ad produced no packfiles",
                argv=["repack", "-ad"],
                detail=f"packs={len(packs)}",
            )
        checks.append(repack_ok)

        r_cg = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["commit-graph", "write", "--reachable"],
            cwd=pack_repo,
            label="R11 commit-graph write --reachable",
        )
        rc_cg_v, _, err_cg_v, _, _ = self._exec_measured(["git", "commit-graph", "verify"], cwd=pack_repo)
        cg_ok = r_cg["ok"] and rc_cg_v == 0
        if r_cg["ok"] and not cg_ok:
            self.record_friction(
                suite="R11",
                level="D2",
                severity="P1",
                title="R11 stock git commit-graph verify failed on arks commit-graph",
                argv=["commit-graph", "write", "--reachable"],
                detail=f"git_verify_rc={rc_cg_v} err={err_cg_v[:250]}",
            )
        checks.append(cg_ok)

        r_cg_sp = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["commit-graph", "write", "--reachable", "--split"],
            cwd=pack_repo,
            label="R11 commit-graph write --reachable --split",
        )
        rc_cg_sp_v, _, err_cg_sp_v, _, _ = self._exec_measured(["git", "commit-graph", "verify"], cwd=pack_repo)
        cg_sp_ok = r_cg_sp["ok"] and rc_cg_sp_v == 0
        if r_cg_sp["ok"] and not cg_sp_ok:
            self.record_friction(
                suite="R11",
                level="D2",
                severity="P1",
                title="R11 stock git commit-graph verify failed on split commit-graph",
                argv=["commit-graph", "write", "--reachable", "--split"],
                detail=f"git_verify_rc={rc_cg_sp_v} err={err_cg_sp_v[:250]}",
            )
        checks.append(cg_sp_ok)

        r_midx = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["multi-pack-index", "write"],
            cwd=pack_repo,
            label="R11 multi-pack-index write",
        )
        rc_midx_v, _, err_midx_v, _, _ = self._exec_measured(["git", "multi-pack-index", "verify"], cwd=pack_repo)
        midx_ok = r_midx["ok"] and rc_midx_v == 0
        if r_midx["ok"] and not midx_ok:
            self.record_friction(
                suite="R11",
                level="D2",
                severity="P1",
                title="R11 stock git multi-pack-index verify failed on arks MIDX",
                argv=["multi-pack-index", "write"],
                detail=f"git_verify_rc={rc_midx_v} err={err_midx_v[:250]}",
            )
        checks.append(midx_ok)

        r_gc = self.run_arks(
            suite="R11",
            level="D2",
            personality="git",
            argv=["gc"],
            cwd=pack_repo,
            label="R11 gc",
        )
        checks.append(r_gc["ok"])
        checks.append(self.run_fsck_oracle("R11", pack_repo, "R11 repack/commit-graph/MIDX/gc"))

        return {"passed": sum(checks), "total": len(checks)}

    # --- R12: SSH Signing, In-Process SSH Transport & arks daemon git:// (Pack C, D2/D3) ---
    def suite_r12(self) -> dict[str, Any]:
        checks: list[bool] = []
        env = {
            "GIT_AUTHOR_NAME": "Dogfood Signer",
            "GIT_AUTHOR_EMAIL": "r12@example.invalid",
            "GIT_COMMITTER_NAME": "Dogfood Signer",
            "GIT_COMMITTER_EMAIL": "r12@example.invalid",
        }

        # --- Part 1: SSH Commit & Tag Signing (gpg.format=ssh) + Stock Git Oracle ---
        key_dir = self.tmp_root / "r12-keys"
        key_dir.mkdir(parents=True, exist_ok=True)
        priv_key = key_dir / "id_ed25519"
        pub_key = key_dir / "id_ed25519.pub"
        rc_kg, _, err_kg, _, _ = self._exec_measured(
            ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "r12@example.invalid", "-f", str(priv_key)],
            cwd=key_dir,
        )
        if rc_kg != 0 or not pub_key.is_file():
            self.record_friction(
                suite="R12",
                level="D2",
                severity="P1",
                title="R12 ephemeral ssh-keygen setup failed",
                argv=["ssh-keygen"],
                detail=err_kg[:250],
            )
            return {"passed": 0, "total": 1}
        os.chmod(priv_key, 0o600)
        pub_line = pub_key.read_text(encoding="utf-8").strip()
        allowed_signers = key_dir / "allowed_signers"
        allowed_signers.write_text(
            f'r12@example.invalid namespaces="git" {pub_line}\n', encoding="utf-8"
        )

        sign_repo = self.tmp_root / "r12-sign"
        sign_repo.mkdir(parents=True, exist_ok=True)
        self.run_arks(suite="R12", level="D2", personality="git", argv=["init", "-b", "main"], cwd=sign_repo, label="R12 init sign repo")
        for k, v in [
            ("user.name", "Dogfood Signer"),
            ("user.email", "r12@example.invalid"),
            ("gpg.format", "ssh"),
            ("user.signingKey", str(priv_key)),
            ("gpg.ssh.allowedSignersFile", str(allowed_signers)),
        ]:
            self.run_arks(suite="R12", level="D2", personality="git", argv=["config", k, v], cwd=sign_repo, label=f"R12 config {k}")

        (sign_repo / "signed.txt").write_text("signed payload v1\n", encoding="utf-8")
        self.run_arks(suite="R12", level="D2", personality="git", argv=["add", "signed.txt"], cwd=sign_repo, label="R12 add signed.txt")
        r_cm_s = self.run_arks(
            suite="R12",
            level="D2",
            personality="git",
            argv=["commit", "-S", "-m", "feat(r12): ssh signed commit"],
            cwd=sign_repo,
            env=env,
            label="R12 commit -S (ssh)",
        )
        r_cat = self.run_arks(
            suite="R12",
            level="D1",
            personality="git",
            argv=["cat-file", "-p", "HEAD"],
            cwd=sign_repo,
            label="R12 cat-file -p HEAD check gpgsig",
        )
        cm_s_ok = r_cm_s["ok"] and r_cat["ok"] and "-----BEGIN SSH SIGNATURE-----" in r_cat["stdout"]
        if r_cm_s["ok"] and not cm_s_ok:
            self.record_friction(
                suite="R12",
                level="D2",
                severity="P1",
                title="R12 commit -S missing SSH signature armor in commit object",
                argv=["commit", "-S", "-m", "..."],
                detail=r_cat["stdout"][:250],
            )
        checks.append(cm_s_ok)

        r_vc = self.run_arks(
            suite="R12",
            level="D2",
            personality="git",
            argv=["verify-commit", "HEAD"],
            cwd=sign_repo,
            label="R12 arks verify-commit HEAD",
        )
        checks.append(r_vc["ok"])

        rc_g_vc, _, err_g_vc, _, _ = self._exec_measured(["git", "verify-commit", "HEAD"], cwd=sign_repo)
        g_vc_ok = rc_g_vc == 0
        if not g_vc_ok:
            self.record_friction(
                suite="R12",
                level="D2",
                severity="P1",
                title="R12 stock git verify-commit failed on arks SSH-signed commit",
                argv=["verify-commit", "HEAD"],
                detail=f"git_rc={rc_g_vc} err={err_g_vc[:250]}",
            )
        checks.append(g_vc_ok)

        r_log_sig = self.run_arks(
            suite="R12",
            level="D1",
            personality="git",
            argv=["log", "--show-signature", "-1"],
            cwd=sign_repo,
            label="R12 log --show-signature -1",
        )
        log_sig_combined = (r_log_sig["stdout"] + "\n" + r_log_sig["stderr"]).lower()
        log_sig_ok = r_log_sig["ok"] and ("good" in log_sig_combined or "signature" in log_sig_combined)
        if r_log_sig["ok"] and not log_sig_ok:
            self.record_friction(
                suite="R12",
                level="D1",
                severity="P1",
                title="R12 log --show-signature omitted signature verification status",
                argv=["log", "--show-signature", "-1"],
                detail=log_sig_combined[:250],
            )
        checks.append(log_sig_ok)

        r_tag_s = self.run_arks(
            suite="R12",
            level="D2",
            personality="git",
            argv=["tag", "-s", "v1.0.0", "-m", "R12 signed tag"],
            cwd=sign_repo,
            env=env,
            label="R12 tag -s v1.0.0",
        )
        r_vt = self.run_arks(
            suite="R12",
            level="D2",
            personality="git",
            argv=["verify-tag", "v1.0.0"],
            cwd=sign_repo,
            label="R12 arks verify-tag v1.0.0",
        )
        checks.append(r_tag_s["ok"] and r_vt["ok"])

        rc_g_vt, _, err_g_vt, _, _ = self._exec_measured(["git", "verify-tag", "v1.0.0"], cwd=sign_repo)
        # Reverse interop: stock git creates an SSH-signed commit and arks verifies it.
        (sign_repo / "signed_by_git.txt").write_text("signed by stock git\n", encoding="utf-8")
        self._exec_measured(["git", "add", "signed_by_git.txt"], cwd=sign_repo)
        rc_g_cm_s, _, err_g_cm_s, _, _ = self._exec_measured(
            ["git", "commit", "-S", "-m", "feat(r12): stock git ssh signed commit"],
            cwd=sign_repo,
            env=env,
        )
        r_vc_rev = self.run_arks(
            suite="R12",
            level="D2",
            personality="git",
            argv=["verify-commit", "HEAD"],
            cwd=sign_repo,
            label="R12 arks verify-commit on stock git SSH signature",
        )
        rev_sig_ok = rc_g_vt == 0 and rc_g_cm_s == 0 and r_vc_rev["ok"]
        if not rev_sig_ok and r_vc_rev["ok"]:
            self.record_friction(
                suite="R12",
                level="D2",
                severity="P1",
                title="R12 stock git verify-tag or reverse SSH sign interop failed",
                argv=["verify-tag", "v1.0.0"],
                detail=f"git_vt_rc={rc_g_vt} err={err_g_vt[:140]} git_cm_rc={rc_g_cm_s} err2={err_g_cm_s[:140]}",
            )
        checks.append(rev_sig_ok)
        checks.append(self.run_fsck_oracle("R12", sign_repo, "R12 SSH signed commits and tags"))

        # --- Part 2: In-Process arks serve SSH Transport (--ssh-listen, --authorized-keys) ---
        ssh_bare = self.tmp_root / "r12-ssh.git"
        self.run_arks(
            suite="R12",
            level="D3",
            personality="git",
            argv=["clone", "--bare", str(sign_repo), str(ssh_bare)],
            cwd=self.tmp_root,
            label="R12 bare mirror for SSH serve",
        )
        auth_keys = key_dir / "authorized_keys"
        auth_keys.write_text(f"{pub_line}\n", encoding="utf-8")
        host_key = key_dir / "ssh_host_ed25519_key"
        self._exec_measured(
            ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(host_key)],
            cwd=key_dir,
        )
        os.chmod(host_key, 0o600)
        srv_home = self.tmp_root / "r12-ssh-home"
        srv_home.mkdir(parents=True, exist_ok=True)
        srv_cfg = self.tmp_root / "r12-serve.conf"
        ssh_port = free_port()
        ssh_listen = f"127.0.0.1:{ssh_port}"
        ssh_err = self.tmp_root / "r12-ssh-serve.err"
        ssh_env = dict(os.environ)
        ssh_env["HOME"] = str(srv_home)
        ssh_env["ARKS_SERVE_CONFIG"] = str(srv_cfg)
        ssh_proc = subprocess.Popen(
            [
                str(self.arks_bin),
                "serve",
                "--no-http",
                "--no-forge",
                "--ssh-listen",
                ssh_listen,
                "--ssh-host-key",
                str(host_key),
                "--authorized-keys",
                str(auth_keys),
                str(ssh_bare),
            ],
            cwd=str(self.tmp_root),
            env=ssh_env,
            stdout=subprocess.DEVNULL,
            stderr=open(ssh_err, "w", encoding="utf-8"),
            text=True,
        )
        self._bg_procs.append(ssh_proc)
        if not wait_port(ssh_port, timeout_s=10.0):
            self.record_friction(
                suite="R12",
                level="D3",
                severity="P1",
                title="R12 arks serve --ssh-listen failed to open port",
                argv=["serve", "--no-http", "--no-forge", "--ssh-listen", ssh_listen],
                detail=ssh_err.read_text(encoding="utf-8", errors="ignore")[:300],
                personality="arks",
            )
            return {"passed": sum(checks), "total": len(checks) + 5}

        r_smoke1 = self.run_arks(
            suite="R12",
            level="D3",
            personality="arks",
            argv=["serve", "ssh-smoke", "--listen", ssh_listen],
            cwd=self.tmp_root,
            env={"HOME": str(srv_home), "ARKS_SERVE_CONFIG": str(srv_cfg)},
            label="R12 serve ssh-smoke --listen",
        )
        smoke1_ok = (
            r_smoke1["ok"]
            and "ssh_banner=ok" in r_smoke1["stdout"]
            and "SSH-2.0-arks" in r_smoke1["stdout"]
        )
        if r_smoke1["ok"] and not smoke1_ok:
            self.record_friction(
                suite="R12",
                level="D3",
                severity="P1",
                title="R12 serve ssh-smoke --listen missing SSH-2.0-arks banner",
                argv=["serve", "ssh-smoke", "--listen", ssh_listen],
                detail=r_smoke1["stdout"][:250],
                personality="arks",
            )
        checks.append(smoke1_ok)

        r_smoke2 = self.run_arks(
            suite="R12",
            level="D3",
            personality="arks",
            argv=["serve", "ssh-smoke", "--git-pack"],
            cwd=srv_home,
            env={"HOME": str(srv_home)},
            label="R12 serve ssh-smoke --git-pack",
        )
        smoke2_ok = (
            r_smoke2["ok"]
            and "server_kexinit=ok" in r_smoke2["stdout"]
            and "git_over_ssh_smoke=ok" in r_smoke2["stdout"]
        )
        if r_smoke2["ok"] and not smoke2_ok:
            self.record_friction(
                suite="R12",
                level="D3",
                severity="P1",
                title="R12 serve ssh-smoke --git-pack missing kexinit/smoke markers",
                argv=["serve", "ssh-smoke", "--git-pack"],
                detail=r_smoke2["stdout"][:250],
                personality="arks",
            )
        checks.append(smoke2_ok)

        ssh_cmd = (
            f'ssh -i "{priv_key.as_posix()}" -o StrictHostKeyChecking=no '
            f"-o UserKnownHostsFile=/dev/null -o IdentitiesOnly=yes -o BatchMode=yes"
        )
        ssh_cli_env = {**env, "GIT_SSH_COMMAND": ssh_cmd}
        ssh_clone = self.tmp_root / "r12-ssh-clone"
        ssh_url = f"ssh://git@127.0.0.1:{ssh_port}/r12-ssh.git"
        r_ssh_cl = self.run_arks(
            suite="R12",
            level="D3",
            personality="git",
            argv=["clone", ssh_url, str(ssh_clone)],
            cwd=self.tmp_root,
            env=ssh_cli_env,
            label="R12 clone over in-process arks SSH",
        )
        ssh_cl_ok = r_ssh_cl["ok"] and (ssh_clone / "signed.txt").is_file()
        if r_ssh_cl["ok"] and not ssh_cl_ok:
            self.record_friction(
                suite="R12",
                level="D3",
                severity="P1",
                title="R12 SSH clone missing signed.txt in worktree",
                argv=["clone", "<ssh_url>", "<tmp>/r12-ssh-clone"],
                detail=f"exists={(ssh_clone / 'signed.txt').is_file()}",
            )
        checks.append(ssh_cl_ok)

        ssh_push_ok = False
        if ssh_cl_ok:
            (ssh_clone / "via_ssh.txt").write_text("pushed over arks in-process ssh\n", encoding="utf-8")
            self.run_arks(suite="R12", level="D2", personality="git", argv=["add", "via_ssh.txt"], cwd=ssh_clone, label="R12 add via_ssh.txt")
            self.run_arks(
                suite="R12",
                level="D2",
                personality="git",
                argv=["commit", "-m", "feat(r12): push over ssh"],
                cwd=ssh_clone,
                env=env,
                label="R12 commit via_ssh.txt",
            )
            r_ssh_push = self.run_arks(
                suite="R12",
                level="D3",
                personality="git",
                argv=["push", "origin", "main"],
                cwd=ssh_clone,
                env=ssh_cli_env,
                label="R12 push over in-process arks SSH",
            )
            r_c_head = self.run_arks(suite="R12", level="D1", personality="git", argv=["rev-parse", "HEAD"], cwd=ssh_clone, label="R12 ssh clone HEAD")
            r_s_head = self.run_arks(suite="R12", level="D1", personality="git", argv=["rev-parse", "refs/heads/main"], cwd=ssh_bare, label="R12 ssh bare HEAD")
            ssh_push_ok = (
                r_ssh_push["ok"]
                and r_c_head["ok"]
                and r_s_head["ok"]
                and r_c_head["stdout"].strip() == r_s_head["stdout"].strip()
            )
            if r_ssh_push["ok"] and not ssh_push_ok:
                self.record_friction(
                    suite="R12",
                    level="D3",
                    severity="P1",
                    title="R12 SSH push server ref mismatch",
                    argv=["push", "origin", "main"],
                    detail=f"client={r_c_head['stdout'].strip()} server={r_s_head['stdout'].strip()}",
                )
        checks.append(ssh_push_ok)
        checks.append(
            self.run_fsck_oracle("R12", ssh_bare, "R12 bare repo after SSH push")
            and (not ssh_cl_ok or self.run_fsck_oracle("R12", ssh_clone, "R12 SSH clone worktree"))
        )

        # --- Part 3: arks daemon Read-Only git:// Transport ---
        daemon_root = self.tmp_root / "r12-daemon-root"
        daemon_root.mkdir(parents=True, exist_ok=True)
        daemon_bare = daemon_root / "pub.git"
        self.run_arks(
            suite="R12",
            level="D3",
            personality="git",
            argv=["clone", "--bare", str(sign_repo), str(daemon_bare)],
            cwd=self.tmp_root,
            label="R12 bare repo for arks daemon",
        )
        d_port = free_port()
        d_err = self.tmp_root / "r12-daemon.err"
        d_proc = subprocess.Popen(
            [
                str(self.arks_bin),
                "daemon",
                "--listen=127.0.0.1",
                f"--port={d_port}",
                "--export-all",
                f"--base-path={daemon_root}",
            ],
            cwd=str(self.tmp_root),
            stdout=subprocess.DEVNULL,
            stderr=open(d_err, "w", encoding="utf-8"),
            text=True,
        )
        self._bg_procs.append(d_proc)
        if not wait_port(d_port, timeout_s=10.0):
            self.record_friction(
                suite="R12",
                level="D3",
                severity="P1",
                title="R12 arks daemon failed to open git:// port",
                argv=["daemon", "--listen=127.0.0.1", f"--port={d_port}"],
                detail=d_err.read_text(encoding="utf-8", errors="ignore")[:300],
                personality="arks",
            )
            return {"passed": sum(checks), "total": len(checks) + 4}

        git_url = f"git://127.0.0.1:{d_port}/pub.git"
        r_lsr = self.run_arks(
            suite="R12",
            level="D3",
            personality="git",
            argv=["ls-remote", git_url],
            cwd=self.tmp_root,
            label="R12 ls-remote over arks daemon git://",
        )
        lsr_ok = r_lsr["ok"] and "refs/heads/main" in r_lsr["stdout"]
        if r_lsr["ok"] and not lsr_ok:
            self.record_friction(
                suite="R12",
                level="D3",
                severity="P1",
                title="R12 ls-remote git:// missing refs/heads/main",
                argv=["ls-remote", "<git_url>"],
                detail=r_lsr["stdout"][:250],
            )
        checks.append(lsr_ok)

        d_clone = self.tmp_root / "r12-daemon-clone"
        r_d_cl = self.run_arks(
            suite="R12",
            level="D3",
            personality="git",
            argv=["clone", git_url, str(d_clone)],
            cwd=self.tmp_root,
            label="R12 clone over arks daemon git://",
        )
        d_cl_ok = r_d_cl["ok"] and (d_clone / "signed.txt").is_file()
        checks.append(d_cl_ok)

        # Read-only git:// daemon must fail closed on push (receive-pack disabled by default).
        d_ro_ok = False
        if d_cl_ok:
            (d_clone / "nope.txt").write_text("should be rejected\n", encoding="utf-8")
            self.run_arks(suite="R12", level="D2", personality="git", argv=["add", "nope.txt"], cwd=d_clone, label="R12 add nope.txt")
            self.run_arks(
                suite="R12",
                level="D2",
                personality="git",
                argv=["commit", "-m", "feat(r12): forbidden git:// push"],
                cwd=d_clone,
                env=env,
                label="R12 commit forbidden git:// push",
            )
            r_d_push = self.run_arks(
                suite="R12",
                level="D3",
                personality="git",
                argv=["push", "origin", "main"],
                cwd=d_clone,
                expect_rc=None,
                label="R12 push over read-only git:// must fail closed",
            )
            d_ro_ok = r_d_push["rc"] != 0
            if not d_ro_ok:
                self.record_friction(
                    suite="R12",
                    level="D3",
                    severity="P0",
                    title="R12 read-only arks daemon accepted unauthenticated receive-pack push",
                    argv=["push", "origin", "main"],
                    detail=f"rc={r_d_push['rc']} out={r_d_push['stdout'][:150]} err={r_d_push['stderr'][:150]}",
                )
        checks.append(d_ro_ok)
        checks.append(self.run_fsck_oracle("R12", d_clone, "R12 daemon git:// clone") if d_cl_ok else False)

        return {"passed": sum(checks), "total": len(checks)}

    # --- R13: Self-Hosted arks serve Full Forge Lifecycle & arks hub (gh) E2E (Pack C, D3/D4) ---
    def suite_r13(self) -> dict[str, Any]:
        checks: list[bool] = []
        env = {
            "GIT_AUTHOR_NAME": "Dogfood Forge",
            "GIT_AUTHOR_EMAIL": "r13@example.invalid",
            "GIT_COMMITTER_NAME": "Dogfood Forge",
            "GIT_COMMITTER_EMAIL": "r13@example.invalid",
        }

        forge_data = self.tmp_root / "r13-forge-data"
        bare = forge_data / "git" / "local" / "demo.git"
        bare.parent.mkdir(parents=True, exist_ok=True)
        self.run_arks(
            suite="R13",
            level="D3",
            personality="git",
            argv=["init", "-q", "--bare", "-b", "main", str(bare)],
            cwd=self.tmp_root,
            label="R13 init bare forge repo",
        )

        http_port = free_port()
        api_port = free_port()
        http_listen = f"127.0.0.1:{http_port}"
        api_listen = f"127.0.0.1:{api_port}"
        srv_home = self.tmp_root / "r13-srv-home"
        srv_home.mkdir(parents=True, exist_ok=True)
        srv_err = self.tmp_root / "r13-serve.err"
        srv_env = dict(os.environ)
        srv_env["HOME"] = str(srv_home)
        srv_env["ARKS_SERVE_CONFIG"] = str(self.tmp_root / "r13-serve.conf")
        srv_proc = subprocess.Popen(
            [
                str(self.arks_bin),
                "serve",
                "--no-ssh",
                "--listen",
                http_listen,
                f"--forge-listen={api_listen}",
                f"--forge-data={forge_data}",
                str(bare),
            ],
            cwd=str(self.tmp_root),
            env=srv_env,
            stdout=subprocess.DEVNULL,
            stderr=open(srv_err, "w", encoding="utf-8"),
            text=True,
        )
        self._bg_procs.append(srv_proc)
        if not (wait_port(http_port, timeout_s=10.0) and wait_port(api_port, timeout_s=10.0)):
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P1",
                title="R13 arks serve HTTP + forge listener failed to start",
                argv=["serve", "--no-ssh", "--listen", http_listen, f"--forge-listen={api_listen}"],
                detail=srv_err.read_text(encoding="utf-8", errors="ignore")[:300],
                personality="arks",
            )
            return {"passed": 0, "total": 1}

        def http_req(
            port: int,
            method: str,
            path: str,
            body: bytes = b"",
            headers: dict[str, str] | None = None,
        ) -> tuple[int, dict[str, str], str]:
            hdrs = {"Host": f"127.0.0.1:{port}", "Connection": "close"}
            if headers:
                hdrs.update(headers)
            req = urllib.request.Request(
                f"http://127.0.0.1:{port}{path}",
                data=body if method in ("POST", "PUT", "PATCH", "DELETE") else None,
                headers=hdrs,
                method=method,
            )
            try:
                with urllib.request.urlopen(req, timeout=10) as resp:
                    return (
                        resp.status,
                        {k.lower(): v for k, v in resp.headers.items()},
                        resp.read().decode("utf-8", errors="replace"),
                    )
            except urllib.error.HTTPError as exc:
                return (
                    exc.code,
                    {k.lower(): v for k, v in exc.headers.items()},
                    exc.read().decode("utf-8", errors="replace"),
                )
            except Exception as exc:
                return (0, {}, str(exc))

        # --- Part 1: Seed via Smart HTTP + SSR Web UI, CSP, XSS Escaping, Health, OpenAPI, CSRF ---
        work = self.tmp_root / "r13-work"
        work.mkdir(parents=True, exist_ok=True)
        http_git_url = f"http://{http_listen}/local/demo.git"
        self.run_arks(suite="R13", level="D2", personality="git", argv=["init", "-b", "main"], cwd=work, label="R13 init client worktree")
        self.run_arks(suite="R13", level="D2", personality="git", argv=["remote", "add", "origin", http_git_url], cwd=work, label="R13 add origin")
        (work / "README.md").write_text("# R13 Self-Hosted Demo\n", encoding="utf-8")
        (work / "xss.txt").write_text("<script>alert('r13-xss')</script>\n", encoding="utf-8")
        self.run_arks(suite="R13", level="D2", personality="git", argv=["add", "README.md", "xss.txt"], cwd=work, label="R13 add initial files")
        self.run_arks(
            suite="R13",
            level="D2",
            personality="git",
            argv=["commit", "-m", "feat(r13): seed <b>demo</b> repo"],
            cwd=work,
            env=env,
            label="R13 seed commit",
        )
        r_seed_push = self.run_arks(
            suite="R13",
            level="D3",
            personality="git",
            argv=["push", "origin", "main"],
            cwd=work,
            label="R13 push seed commit to arks serve",
        )
        checks.append(r_seed_push["ok"])

        st_root, hdr_root, body_root = http_req(http_port, "GET", "/")
        ui_ok = (
            st_root == 200
            and "content-security-policy" in hdr_root
            and 'hx-boost="true"' in body_root
            and "<b>demo</b>" not in body_root
        )
        if not ui_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P1",
                title="R13 SSR Web UI root failed CSP/hx-boost/XSS-escape check",
                argv=["GET", "/"],
                detail=f"status={st_root} has_csp={'content-security-policy' in hdr_root} body={body_root[:200]}",
                personality="arks",
            )
        checks.append(ui_ok)

        pages_status = {p: http_req(http_port, "GET", p)[0] for p in ("/issues", "/pulls", "/releases", "/livez", "/readyz", "/healthz")}
        pages_ok = all(code == 200 for code in pages_status.values())
        if not pages_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P1",
                title="R13 Web UI or health endpoint returned non-200",
                argv=["GET", "/issues|/pulls|/releases|/livez|/readyz|/healthz"],
                detail=str(pages_status),
                personality="arks",
            )
        checks.append(pages_ok)

        st_oas, _, body_oas = http_req(http_port, "GET", "/api/v1/openapi.json")
        oas_ok = False
        oas_paths: set[str] = set()
        if st_oas == 200:
            try:
                doc = json.loads(body_oas)
                oas_paths = set(doc.get("paths", {}).keys())
                kinetic_leak = any(
                    any(tok in p.lower() for tok in ("kinetic", "revset", "sandbox", "swarm"))
                    for p in oas_paths
                )
                oas_ok = doc.get("openapi") == "3.1.0" and "/api/v1/openapi.json" in oas_paths and not kinetic_leak
            except Exception:
                oas_ok = False
        if not oas_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P1",
                title="R13 GET /api/v1/openapi.json invalid or leaked Kinetic route",
                argv=["GET", "/api/v1/openapi.json"],
                detail=f"status={st_oas} len={len(body_oas)}",
                personality="arks",
            )
        checks.append(oas_ok)

        r_cli_oas = self.run_arks(
            suite="R13",
            level="D3",
            personality="arks",
            argv=["serve", "openapi"],
            cwd=self.tmp_root,
            label="R13 arks serve openapi CLI matches live HTTP",
        )
        cli_oas_ok = False
        if r_cli_oas["ok"] and oas_ok:
            try:
                cli_doc = json.loads(r_cli_oas["stdout"])
                cli_oas_ok = cli_doc.get("openapi") == "3.1.0" and set(cli_doc.get("paths", {}).keys()) == oas_paths
            except Exception:
                cli_oas_ok = False
        if r_cli_oas["ok"] and not cli_oas_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P1",
                title="R13 arks serve openapi CLI drifted from live /api/v1/openapi.json",
                argv=["serve", "openapi"],
                detail=f"http_paths={len(oas_paths)}",
                personality="arks",
            )
        checks.append(cli_oas_ok)

        # Cross-site POST mutation must be rejected fail-closed (CSRF / Sec-Fetch-Site defense).
        st_csrf, _, body_csrf = http_req(
            http_port,
            "POST",
            "/issues",
            body=b"title=evil&body=csrf",
            headers={
                "Content-Type": "application/x-www-form-urlencoded",
                "Origin": "https://evil.example.invalid",
                "Sec-Fetch-Site": "cross-site",
            },
        )
        csrf_ok = st_csrf in (401, 403)
        if not csrf_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P0",
                title="R13 cross-site POST /issues was not rejected by CSRF guard",
                argv=["POST", "/issues"],
                detail=f"status={st_csrf} body={body_csrf[:200]}",
                personality="arks",
            )
        checks.append(csrf_ok)

        # --- Part 2: Branch Rulesets & Webhook SSRF Guard ---
        # Register `local/demo` on the forge API before applying repository rulesets.
        r13_home = self.tmp_root / "r13-hub-home"
        r13_home.mkdir(parents=True, exist_ok=True)
        hub_env = {
            "HOME": str(r13_home),
            "ARKS_HUB_API": f"http://{api_listen}",
            "ARKS_HUB_CLIENT_STATE": str(r13_home / "hub-state.json"),
        }
        self.run_arks(suite="R13", level="D3", personality="gh", argv=["auth", "login"], cwd=work, env=hub_env, label="R13 gh auth login")
        self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["repo", "create", "demo", "--public", "--description", "r13 demo repo"],
            cwd=work,
            env=hub_env,
            expect_rc=None,
            label="R13 gh repo create demo",
        )
        r13_token_file = r13_home / ".config" / "arks" / "hub-token"
        r13_token = r13_token_file.read_text(encoding="utf-8").strip() if r13_token_file.is_file() else "local-dev-token"

        ruleset_payload = json.dumps(
            {
                "name": "protect main",
                "target": "branch",
                "enforcement": "active",
                "conditions": {"ref_name": {"include": ["~DEFAULT_BRANCH"], "exclude": []}},
                "rules": [{"type": "deletion"}, {"type": "non_fast_forward"}],
            }
        ).encode("utf-8")
        st_rs, _, body_rs = http_req(
            api_port,
            "POST",
            "/repos/local/demo/rulesets",
            body=ruleset_payload,
            headers={
                "Authorization": f"token {r13_token}",
                "Content-Type": "application/json",
            },
        )
        rs_ok = st_rs == 201
        if not rs_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P1",
                title="R13 POST /repos/local/demo/rulesets failed",
                argv=["POST", "/repos/local/demo/rulesets"],
                detail=f"status={st_rs} body={body_rs[:200]}",
                personality="arks",
            )
        checks.append(rs_ok)

        r_del_ref = self.run_arks(
            suite="R13",
            level="D3",
            personality="git",
            argv=["push", "origin", ":refs/heads/main"],
            cwd=work,
            expect_rc=None,
            label="R13 protected branch deletion refused by ruleset",
        )
        del_ref_ok = r_del_ref["rc"] != 0 and "remote rejected" in r_del_ref["stderr"]
        if not del_ref_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P0",
                title="R13 protected main branch deletion was not rejected by ruleset",
                argv=["push", "origin", ":refs/heads/main"],
                detail=f"rc={r_del_ref['rc']} err={r_del_ref['stderr'][:250]}",
            )
        checks.append(del_ref_ok)

        # Create a divergent commit and verify --force push is rejected, then fast-forward succeeds.
        (work / "ff.txt").write_text("ff commit\n", encoding="utf-8")
        self.run_arks(suite="R13", level="D2", personality="git", argv=["add", "ff.txt"], cwd=work, label="R13 add ff.txt")
        self.run_arks(suite="R13", level="D2", personality="git", argv=["commit", "-m", "feat(r13): ff commit"], cwd=work, env=env, label="R13 ff commit")
        r_ff_push = self.run_arks(suite="R13", level="D3", personality="git", argv=["push", "origin", "main"], cwd=work, label="R13 fast-forward push allowed")
        self.run_arks(suite="R13", level="D2", personality="git", argv=["commit", "--amend", "-m", "feat(r13): rewritten history"], cwd=work, env=env, label="R13 amend for force push test")
        r_fp = self.run_arks(
            suite="R13",
            level="D3",
            personality="git",
            argv=["push", "--force", "origin", "main"],
            cwd=work,
            expect_rc=None,
            label="R13 force push refused by ruleset",
        )
        # Reset local worktree back to origin/main so downstream PR flow has clean lineage.
        self.run_arks(suite="R13", level="D2", personality="git", argv=["fetch", "origin"], cwd=work, label="R13 fetch origin")
        self.run_arks(suite="R13", level="D2", personality="git", argv=["reset", "--hard", "origin/main"], cwd=work, label="R13 reset to origin/main")
        fp_ok = r_ff_push["ok"] and r_fp["rc"] != 0 and "remote rejected" in r_fp["stderr"]
        if not fp_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P0",
                title="R13 ruleset non_fast_forward force push or fast-forward check failed",
                argv=["push", "--force", "origin", "main"],
                detail=f"ff_ok={r_ff_push['ok']} fp_rc={r_fp['rc']} err={r_fp['stderr'][:250]}",
            )
        checks.append(fp_ok)

        # Webhook SSRF guard: create hook pointing to cloud metadata IP, trigger delivery via push, verify 403 block.
        hook_payload = json.dumps(
            {
                "url": "http://169.254.169.254/latest/meta-data/",
                "secret": "r13-secret",
                "events": ["push"],
            }
        ).encode("utf-8")
        st_hk, _, body_hk = http_req(
            http_port,
            "POST",
            "/repos/local/demo/hooks",
            body=hook_payload,
            headers={"Content-Type": "application/json"},
        )
        ssrf_ok = False
        if st_hk in (400, 403, 422):
            ssrf_ok = True
        elif st_hk in (200, 201):
            # Trigger push delivery and verify delivery log records 403 SSRF block.
            (work / "hook_trigger.txt").write_text("trigger webhook\n", encoding="utf-8")
            self.run_arks(suite="R13", level="D2", personality="git", argv=["add", "hook_trigger.txt"], cwd=work, label="R13 add hook_trigger.txt")
            self.run_arks(suite="R13", level="D2", personality="git", argv=["commit", "-m", "chore(r13): trigger webhook ssrf check"], cwd=work, env=env, label="R13 commit hook trigger")
            self.run_arks(suite="R13", level="D3", personality="git", argv=["push", "origin", "main"], cwd=work, label="R13 push hook trigger")
            st_wh_page, _, body_wh_page = http_req(http_port, "GET", "/settings/webhooks")
            ssrf_ok = st_wh_page == 200 and "403" in body_wh_page
        if not ssrf_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P0",
                title="R13 webhook SSRF guard did not block metadata IP (169.254.169.254)",
                argv=["POST", "/repos/local/demo/hooks"],
                detail=f"hook_status={st_hk} body={body_hk[:200]}",
                personality="arks",
            )
        checks.append(ssrf_ok)

        # --- Part 3: arks hub (gh personality) Full Issue, PR & Release Lifecycle against arks serve ---

        r_ic = self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["issue", "create", "-R", "local/demo", "--title", "Pack C issue", "--body", "repro details"],
            cwd=work,
            env=hub_env,
            label="R13 gh issue create",
        )
        r_il = self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["issue", "list", "-R", "local/demo", "--json", "number,title"],
            cwd=work,
            env=hub_env,
            label="R13 gh issue list",
        )
        issue_create_ok = r_ic["ok"] and r_il["ok"] and "Pack C issue" in r_il["stdout"]
        if r_ic["ok"] and r_il["ok"] and not issue_create_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P1",
                title="R13 gh issue list missing newly created issue",
                argv=["issue", "list", "-R", "local/demo"],
                detail=r_il["stdout"][:250],
                personality="gh",
            )
        checks.append(issue_create_ok)

        r_icom = self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["issue", "comment", "1", "-R", "local/demo", "--body", "triaged in R13"],
            cwd=work,
            env=hub_env,
            label="R13 gh issue comment 1",
        )
        r_iclose = self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["issue", "close", "1", "-R", "local/demo"],
            cwd=work,
            env=hub_env,
            label="R13 gh issue close 1",
        )
        checks.append(r_icom["ok"] and r_iclose["ok"])

        # Feature branch -> push -> PR create -> view -> merge
        self.run_arks(suite="R13", level="D2", personality="git", argv=["switch", "-c", "feat/r13-pr"], cwd=work, label="R13 switch -c feat/r13-pr")
        (work / "pr_feature.txt").write_text("feature via PR\n", encoding="utf-8")
        self.run_arks(suite="R13", level="D2", personality="git", argv=["add", "pr_feature.txt"], cwd=work, label="R13 add pr_feature.txt")
        self.run_arks(suite="R13", level="D2", personality="git", argv=["commit", "-m", "feat(r13): pr feature"], cwd=work, env=env, label="R13 commit pr feature")
        self.run_arks(suite="R13", level="D3", personality="git", argv=["push", "origin", "feat/r13-pr"], cwd=work, label="R13 push feat/r13-pr")

        r_prc = self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["pr", "create", "-R", "local/demo", "--base", "main", "--head", "feat/r13-pr", "--title", "Pack C PR", "--body", "verify merge"],
            cwd=work,
            env=hub_env,
            label="R13 gh pr create",
        )
        checks.append(r_prc["ok"])

        r_prv = self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["pr", "view", "1", "-R", "local/demo", "--json", "number,title,state"],
            cwd=work,
            env=hub_env,
            label="R13 gh pr view 1",
        )
        r_prm = self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["pr", "merge", "1", "-R", "local/demo", "--merge"],
            cwd=work,
            env=hub_env,
            label="R13 gh pr merge 1",
        )
        pr_merge_ok = r_prv["ok"] and "Pack C PR" in r_prv["stdout"] and r_prm["ok"]
        if r_prv["ok"] and r_prm["ok"] and not pr_merge_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P1",
                title="R13 gh pr view 1 missing PR title",
                argv=["pr", "view", "1", "-R", "local/demo"],
                detail=r_prv["stdout"][:250],
                personality="gh",
            )
        checks.append(pr_merge_ok)

        r_relc = self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["release", "create", "v0.1.0", "-R", "local/demo", "--title", "v0.1.0", "--notes", "Pack C release"],
            cwd=work,
            env=hub_env,
            label="R13 gh release create v0.1.0",
        )
        r_rell = self.run_arks(
            suite="R13",
            level="D3",
            personality="gh",
            argv=["release", "list", "-R", "local/demo"],
            cwd=work,
            env=hub_env,
            label="R13 gh release list",
        )
        rel_ok = r_relc["ok"] and r_rell["ok"] and "v0.1.0" in r_rell["stdout"]
        if r_relc["ok"] and r_rell["ok"] and not rel_ok:
            self.record_friction(
                suite="R13",
                level="D3",
                severity="P1",
                title="R13 gh release list missing created release v0.1.0",
                argv=["release", "list", "-R", "local/demo"],
                detail=r_rell["stdout"][:250],
                personality="gh",
            )
        checks.append(rel_ok)

        checks.append(
            self.run_fsck_oracle("R13", work, "R13 client worktree")
            and self.run_fsck_oracle("R13", bare, "R13 self-hosted bare repo")
        )

        return {"passed": sum(checks), "total": len(checks)}

    # ------------------------------------------------------------------
    # R14 — Pack D: Multi-Session Concurrency, Linked Worktrees, Leases & Stale Locks (D1/D2)
    # ------------------------------------------------------------------
    def suite_r14(self) -> dict[str, Any]:
        repo = self.make_isolated_clone("r14-concurrency")
        checks: list[bool] = []
        env = self._owner_env()

        # 1. Create 4 linked worktrees on distinct branches via arks worktree add
        wt_dirs = [self.tmp_root / f"r14-wt-{i}" for i in range(4)]
        wt_add_ok = True
        for i, wt_dir in enumerate(wt_dirs):
            r_wt = self.run_arks(
                suite="R14",
                level="D2",
                personality="git",
                argv=["worktree", "add", "-b", f"r14-lane-{i}", str(wt_dir), "HEAD"],
                cwd=repo,
                label=f"R14 worktree add r14-lane-{i}",
            )
            if not (r_wt["ok"] and (wt_dir / ".git").is_file()):
                wt_add_ok = False
        checks.append(wt_add_ok)

        # 2. worktree list --porcelain parity against stock git
        r_wtl = self.run_arks(
            suite="R14",
            level="D1",
            personality="git",
            argv=["worktree", "list", "--porcelain"],
            cwd=repo,
            oracle_argv=["worktree", "list", "--porcelain"],
            compare_stdout=True,
            label="R14 worktree list --porcelain",
        )
        wtl_ok = r_wtl["ok"] and all(f"branch refs/heads/r14-lane-{i}" in r_wtl["stdout"] for i in range(4))
        checks.append(wtl_ok)

        # 3. True N-way parallel concurrent add + commit across 4 linked worktrees sharing one .git common dir
        barrier = threading.Barrier(4)

        def _worker(lane_idx: int) -> dict[str, Any]:
            wdir = wt_dirs[lane_idx]
            w_env = os.environ.copy()
            w_env.update(env)
            w_env["ARKS_PERSONALITY"] = "git"
            steps: list[dict[str, Any]] = []
            try:
                barrier.wait(timeout=15)
            except threading.BrokenBarrierError:
                return {"lane": lane_idx, "ok": False, "steps": [], "error": "barrier broken"}

            for batch in (1, 2):
                for suffix in ("a", "b", "c"):
                    (wdir / f"lane_{lane_idx}_{suffix}.txt").write_text(
                        f"lane={lane_idx} file={suffix} batch={batch}\n", encoding="utf-8"
                    )
                for cmd_argv in (
                    ["add", f"lane_{lane_idx}_a.txt", f"lane_{lane_idx}_b.txt", f"lane_{lane_idx}_c.txt"],
                    ["commit", "-m", f"feat(r14): lane {lane_idx} concurrent batch {batch}"],
                ):
                    t0 = time.perf_counter()
                    proc = subprocess.run(
                        [str(self.arks_bin), *cmd_argv],
                        cwd=str(wdir),
                        env=w_env,
                        text=True,
                        capture_output=True,
                        timeout=60,
                    )
                    dur_ms = round((time.perf_counter() - t0) * 1000.0, 2)
                    steps.append(
                        {
                            "argv": cmd_argv,
                            "rc": proc.returncode,
                            "stdout": proc.stdout or "",
                            "stderr": proc.stderr or "",
                            "duration_ms": dur_ms,
                        }
                    )
                    if proc.returncode != 0:
                        return {
                            "lane": lane_idx,
                            "ok": False,
                            "steps": steps,
                            "error": f"{cmd_argv[0]} rc={proc.returncode}: {(proc.stderr or proc.stdout).strip()[:200]}",
                        }
            return {"lane": lane_idx, "ok": True, "steps": steps, "error": ""}

        worker_results: list[dict[str, Any]] = []
        if wt_add_ok:
            with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
                futs = [pool.submit(_worker, i) for i in range(4)]
                worker_results = [f.result() for f in futs]

        parallel_ok = len(worker_results) == 4 and all(w["ok"] for w in worker_results)
        for w in worker_results:
            for st in w["steps"]:
                fid = None
                sev = None
                if st["rc"] != 0:
                    sev = "P0" if "panicked at" in st["stderr"] or st["rc"] in (101, -11, -6) else "P1"
                    fid = self.record_friction(
                        suite="R14",
                        level="D2",
                        severity=sev,
                        title=f"R14 parallel worktree lane-{w['lane']} {st['argv'][0]} failed",
                        argv=st["argv"],
                        detail=(st["stderr"] or st["stdout"]).strip()[:300],
                    )
                self.telemetry.append(
                    {
                        "ts": utc_now(),
                        "wave": self.wave,
                        "suite": "R14",
                        "level": "D2",
                        "personality": "git",
                        "argv": [self.sanitize(a) for a in st["argv"]],
                        "exit_code": st["rc"],
                        "duration_ms": st["duration_ms"],
                        "max_rss_kb": None,
                        "oracle_exit_code": 0,
                        "oracle_match": st["rc"] == 0,
                        "fallback_used": False,
                        "friction_id": fid,
                        "severity": sev,
                        "stderr_excerpt": self.sanitize(st["stderr"].strip()[:300]),
                    }
                )
        checks.append(parallel_ok)

        # 4. Verify all 4 parallel branch tips resolve cleanly, are distinct, and contain batch 2 content
        branch_oids: set[str] = set()
        tips_ok = parallel_ok
        for i in range(4):
            r_rp = self.run_arks(
                suite="R14",
                level="D1",
                personality="git",
                argv=["rev-parse", f"r14-lane-{i}"],
                cwd=repo,
                oracle_argv=["rev-parse", f"r14-lane-{i}"],
                compare_stdout=True,
                label=f"R14 rev-parse r14-lane-{i}",
            )
            r_sh = self.run_arks(
                suite="R14",
                level="D1",
                personality="git",
                argv=["show", f"r14-lane-{i}:lane_{i}_a.txt"],
                cwd=repo,
                oracle_argv=["show", f"r14-lane-{i}:lane_{i}_a.txt"],
                compare_stdout=True,
                label=f"R14 show r14-lane-{i}:lane_{i}_a.txt",
            )
            if r_rp["ok"] and r_sh["ok"] and f"lane={i} file=a batch=2" in r_sh["stdout"]:
                branch_oids.add(r_rp["stdout"].strip())
            else:
                tips_ok = False
        tips_ok = tips_ok and len(branch_oids) == 4
        checks.append(tips_ok)

        # 5. Cross-worktree shared durable arks lease visibility & contention (wt0 grants -> wt1 contends -> wt2 inspects)
        r_lg = self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "grant", "lane:r14:hotfile", "--holder", "agent-wt0", "--ttl-secs", "60"],
            cwd=wt_dirs[0] if wt_dirs[0].is_dir() else repo,
            label="R14 lease grant from wt0",
        )
        grant_ok = r_lg["ok"] and "lane:r14:hotfile" in r_lg["stdout"] and "agent-wt0" in r_lg["stdout"]
        if r_lg["ok"] and not grant_ok:
            self.record_friction(
                suite="R14",
                level="D2",
                severity="P1",
                title="R14 lease grant stdout missing resource or holder",
                argv=["lease", "grant", "lane:r14:hotfile", "--holder", "agent-wt0", "--ttl-secs", "60"],
                detail=r_lg["stdout"][:250],
                personality="arks",
            )
        checks.append(grant_ok)

        # Second linked worktree (wt1) MUST see the shared common-dir lease and fail closed!
        r_lc = self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "grant", "lane:r14:hotfile", "--holder", "agent-wt1", "--ttl-secs", "60"],
            cwd=wt_dirs[1] if wt_dirs[1].is_dir() else repo,
            expect_rc=None,
            label="R14 cross-worktree lease contention from wt1",
        )
        contend_ok = r_lc["rc"] != 0
        if not contend_ok:
            self.record_friction(
                suite="R14",
                level="D2",
                severity="P0",
                title="R14 cross-worktree lease grant from wt1 bypassed wt0 active lease",
                argv=["lease", "grant", "lane:r14:hotfile", "--holder", "agent-wt1", "--ttl-secs", "60"],
                detail=(r_lc["stdout"] + r_lc["stderr"])[:300],
                personality="arks",
            )
        checks.append(contend_ok)

        # Third linked worktree (wt2) inspects shared lease via --json
        r_li = self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "inspect", "--json"],
            cwd=wt_dirs[2] if wt_dirs[2].is_dir() else repo,
            label="R14 cross-worktree lease inspect --json from wt2",
        )
        inspect_ok = r_li["ok"] and "lane:r14:hotfile" in r_li["stdout"] and "agent-wt0" in r_li["stdout"]
        if r_li["ok"] and not inspect_ok:
            self.record_friction(
                suite="R14",
                level="D2",
                severity="P1",
                title="R14 lease inspect --json from wt2 did not see wt0 lease",
                argv=["lease", "inspect", "--json"],
                detail=r_li["stdout"][:300],
                personality="arks",
            )
        checks.append(inspect_ok)

        # Release by wt0 -> re-grant by wt1 -> release by wt1
        r_lrel0 = self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "release", "lane:r14:hotfile", "--holder", "agent-wt0"],
            cwd=wt_dirs[0] if wt_dirs[0].is_dir() else repo,
            label="R14 lease release by wt0",
        )
        r_lg1 = self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "grant", "lane:r14:hotfile", "--holder", "agent-wt1", "--ttl-secs", "60"],
            cwd=wt_dirs[1] if wt_dirs[1].is_dir() else repo,
            label="R14 lease re-grant by wt1 after release",
        )
        r_lrel1 = self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "release", "lane:r14:hotfile", "--holder", "agent-wt1"],
            cwd=wt_dirs[1] if wt_dirs[1].is_dir() else repo,
            label="R14 lease release by wt1",
        )
        checks.append(r_lrel0["ok"] and r_lg1["ok"] and r_lrel1["ok"])

        # Short-TTL (1s) lease expiry -> arks lease expire --json -> reclaim by new holder
        r_lt1 = self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "grant", "lane:r14:ephemeral", "--holder", "agent-short", "--ttl-secs", "1"],
            cwd=repo,
            label="R14 lease grant short TTL 1s",
        )
        time.sleep(1.5)
        r_lexp = self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "expire", "--json"],
            cwd=repo,
            label="R14 lease expire --json after TTL",
        )
        r_lrec = self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "grant", "lane:r14:ephemeral", "--holder", "agent-reclaimer", "--ttl-secs", "60"],
            cwd=repo,
            label="R14 lease reclaim after expiry",
        )
        self.run_arks(
            suite="R14",
            level="D2",
            personality="arks",
            argv=["lease", "release", "lane:r14:ephemeral", "--holder", "agent-reclaimer"],
            cwd=repo,
            expect_rc=None,
            label="R14 lease cleanup ephemeral",
        )
        checks.append(r_lt1["ok"] and r_lexp["ok"] and r_lrec["ok"])

        # 6. worktree remove (wt0..wt2) + manual rmtree(wt3) + worktree prune
        rem_ok = True
        for i in range(3):
            r_rm = self.run_arks(
                suite="R14",
                level="D2",
                personality="git",
                argv=["worktree", "remove", str(wt_dirs[i])],
                cwd=repo,
                label=f"R14 worktree remove r14-wt-{i}",
            )
            if not (r_rm["ok"] and not wt_dirs[i].exists()):
                rem_ok = False
        shutil.rmtree(wt_dirs[3], ignore_errors=True)
        r_pr = self.run_arks(
            suite="R14",
            level="D2",
            personality="git",
            argv=["worktree", "prune"],
            cwd=repo,
            label="R14 worktree prune missing wt3",
        )
        r_wtl_after = self.run_arks(
            suite="R14",
            level="D1",
            personality="git",
            argv=["worktree", "list", "--porcelain"],
            cwd=repo,
            oracle_argv=["worktree", "list", "--porcelain"],
            compare_stdout=True,
            label="R14 worktree list after remove/prune",
        )
        prune_ok = (
            rem_ok
            and r_pr["ok"]
            and r_wtl_after["ok"]
            and all(f"r14-wt-{i}" not in r_wtl_after["stdout"] for i in range(4))
        )
        checks.append(prune_ok)

        # 7. arks lock inspect & lock clear --stale dead-PID vs live-PID vs unknown-liveness safety
        dead_pid = 99999999
        while pathlib.Path(f"/proc/{dead_pid}").exists():
            dead_pid += 1
        live_pid = os.getpid()
        locks_dir = repo / ".git" / "refs" / "heads"
        stale_lock = locks_dir / "r14-stale.lock"
        live_lock = locks_dir / "r14-live.lock"
        unknown_lock = locks_dir / "r14-unknown.lock"
        stale_lock.write_text(f"{dead_pid}\n", encoding="utf-8")
        live_lock.write_text(f"{live_pid}\n", encoding="utf-8")
        unknown_lock.write_text("opaque-lock-payload\n", encoding="utf-8")
        try:
            r_lki = self.run_arks(
                suite="R14",
                level="D1",
                personality="arks",
                argv=["lock", "inspect"],
                cwd=repo,
                label="R14 lock inspect classification",
            )
            lki_lines = r_lki["stdout"].splitlines()
            has_stale = any("r14-stale.lock" in ln and "stale-candidate" in ln for ln in lki_lines)
            has_live = any("r14-live.lock" in ln and "live-holder" in ln for ln in lki_lines)
            has_unknown = any("r14-unknown.lock" in ln and "unknown-liveness" in ln for ln in lki_lines)
            lki_ok = r_lki["ok"] and has_stale and has_live and has_unknown
            if r_lki["ok"] and not lki_ok:
                self.record_friction(
                    suite="R14",
                    level="D1",
                    severity="P1",
                    title="R14 lock inspect misclassified stale/live/unknown lock files",
                    argv=["lock", "inspect"],
                    detail=f"stale={has_stale} live={has_live} unknown={has_unknown}",
                    personality="arks",
                )
            checks.append(lki_ok)

            # Clear dead-PID lock cleanly
            r_cs = self.run_arks(
                suite="R14",
                level="D2",
                personality="arks",
                argv=["lock", "clear", "--stale", str(stale_lock)],
                cwd=repo,
                label="R14 lock clear --stale dead PID",
            )
            cs_ok = r_cs["ok"] and not stale_lock.exists()
            if r_cs["ok"] and not cs_ok:
                self.record_friction(
                    suite="R14",
                    level="D2",
                    severity="P1",
                    title="R14 lock clear --stale exited 0 without removing dead-PID lock",
                    argv=["lock", "clear", "--stale", "<stale-lock>"],
                    detail="stale lock file still present",
                    personality="arks",
                )
            checks.append(cs_ok)

            # Refuse live-PID lock fail-closed and preserve file
            r_cl = self.run_arks(
                suite="R14",
                level="D2",
                personality="arks",
                argv=["lock", "clear", "--stale", str(live_lock)],
                cwd=repo,
                expect_rc=None,
                label="R14 lock clear --stale refuses live PID",
            )
            cl_ok = r_cl["rc"] != 0 and live_lock.exists()
            if not cl_ok:
                self.record_friction(
                    suite="R14",
                    level="D2",
                    severity="P0",
                    title="R14 lock clear --stale failed to protect live-PID lock file",
                    argv=["lock", "clear", "--stale", "<live-lock>"],
                    detail=f"rc={r_cl['rc']} exists={live_lock.exists()}",
                    personality="arks",
                )
            checks.append(cl_ok)

            # Refuse unknown-liveness lock without --force-stale, then clear WITH --force-stale
            r_cu_deny = self.run_arks(
                suite="R14",
                level="D2",
                personality="arks",
                argv=["lock", "clear", "--stale", str(unknown_lock)],
                cwd=repo,
                expect_rc=None,
                label="R14 lock clear --stale refuses unknown liveness",
            )
            r_cu_force = self.run_arks(
                suite="R14",
                level="D2",
                personality="arks",
                argv=["lock", "clear", "--stale", "--force-stale", str(unknown_lock)],
                cwd=repo,
                label="R14 lock clear --stale --force-stale unknown liveness",
            )
            cu_ok = r_cu_deny["rc"] != 0 and r_cu_force["ok"] and not unknown_lock.exists()
            if not cu_ok:
                self.record_friction(
                    suite="R14",
                    level="D2",
                    severity="P1",
                    title="R14 lock clear --stale unknown-liveness guard or --force-stale failed",
                    argv=["lock", "clear", "--stale", "--force-stale", "<unknown-lock>"],
                    detail=f"deny_rc={r_cu_deny['rc']} force_ok={r_cu_force['ok']} exists={unknown_lock.exists()}",
                    personality="arks",
                )
            checks.append(cu_ok)
        finally:
            for lf in (stale_lock, live_lock, unknown_lock):
                if lf.exists():
                    lf.unlink()

        # 8. External stock-git integrity oracle
        checks.append(self.run_fsck_oracle("R14", repo, "R14 concurrent worktrees, leases & lock recovery"))
        return {"passed": sum(checks), "total": len(checks)}

    # ------------------------------------------------------------------
    # R15 — Pack D: IDE Drop-In -z Porcelain, Unicode/Spaces, Symlinks, Exec Bits, CRLF & Unborn HEAD (D1/D2)
    # ------------------------------------------------------------------
    def suite_r15(self) -> dict[str, Any]:
        repo = self.tmp_root / "r15-edge-paths"
        repo.mkdir(parents=True, exist_ok=True)
        checks: list[bool] = []
        env = self._owner_env()

        # 1. Unborn HEAD edge cases (init -b main, status --porcelain=v2 --branch -z, rev-parse HEAD, branch)
        r_init = self.run_arks(
            suite="R15",
            level="D2",
            personality="git",
            argv=["init", "-b", "main"],
            cwd=repo,
            label="R15 init -b main (unborn HEAD)",
        )
        self.run_arks(suite="R15", level="D2", personality="git", argv=["config", "user.name", OWNER_NAME], cwd=repo, label="R15 config user.name")
        self.run_arks(suite="R15", level="D2", personality="git", argv=["config", "user.email", OWNER_EMAIL], cwd=repo, label="R15 config user.email")
        self.run_arks(suite="R15", level="D2", personality="git", argv=["config", "core.autocrlf", "false"], cwd=repo, label="R15 config core.autocrlf false")

        r_unborn_st = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["status", "--porcelain=v2", "--branch", "-z"],
            cwd=repo,
            oracle_argv=["status", "--porcelain=v2", "--branch", "-z"],
            compare_stdout=True,
            label="R15 unborn HEAD status --porcelain=v2 --branch -z",
        )
        checks.append(r_init["ok"] and r_unborn_st["ok"])

        r_unborn_rp = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["rev-parse", "--verify", "HEAD"],
            cwd=repo,
            expect_rc=None,
            oracle_argv=["rev-parse", "--verify", "HEAD"],
            label="R15 unborn HEAD rev-parse --verify HEAD",
        )
        r_unborn_br = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["branch"],
            cwd=repo,
            oracle_argv=["branch"],
            compare_stdout=True,
            label="R15 unborn HEAD branch",
        )
        checks.append(r_unborn_rp["rc"] != 0 and r_unborn_rp["ok"] and r_unborn_br["ok"])

        # Stage initial file on unborn HEAD and verify diff --cached --raw -z vs stock git
        (repo / "README.md").write_text("# R15 edge paths\n", encoding="utf-8")
        self.run_arks(suite="R15", level="D2", personality="git", argv=["add", "README.md"], cwd=repo, label="R15 add README.md on unborn HEAD")
        r_unborn_diff = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["diff", "--cached", "--raw", "-z"],
            cwd=repo,
            oracle_argv=["diff", "--cached", "--raw", "-z"],
            compare_stdout=True,
            label="R15 unborn HEAD diff --cached --raw -z",
        )
        r_init_commit = self.run_arks(
            suite="R15",
            level="D2",
            personality="git",
            argv=["commit", "-m", "chore(r15): initial commit"],
            cwd=repo,
            env=env,
            label="R15 initial commit",
        )
        checks.append(r_unborn_diff["ok"] and r_init_commit["ok"])

        # 2. Unicode + spaces + brackets paths & NUL-delimited (-z) IDE drop-in porcelain parity
        space_rel = "dir with spaces/my file.txt"
        unicode_rel = "caf\u00e9/\u65e5\u672c\u8a9e.txt"
        bracket_rel = "nested/sub dir/item [1].txt"
        untracked_rel = "dir with spaces/untracked na\u00efve.txt"

        for rel, body in (
            (space_rel, "space v1\n"),
            (unicode_rel, "unicode v1\n"),
            (bracket_rel, "bracket v1\n"),
        ):
            p = repo / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(body, encoding="utf-8")
        self.run_arks(
            suite="R15",
            level="D2",
            personality="git",
            argv=["add", space_rel, unicode_rel, bracket_rel],
            cwd=repo,
            label="R15 add Unicode/space paths",
        )
        self.run_arks(
            suite="R15",
            level="D2",
            personality="git",
            argv=["commit", "-m", "feat(r15): add Unicode and space paths"],
            cwd=repo,
            env=env,
            label="R15 commit Unicode/space paths",
        )

        # ls-files -z exact parity (unquoted UTF-8 + NUL separated)
        r_lsf = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["ls-files", "-z"],
            cwd=repo,
            oracle_argv=["ls-files", "-z"],
            compare_stdout=True,
            label="R15 ls-files -z Unicode/spaces",
        )
        checks.append(r_lsf["ok"] and f"{unicode_rel}\x00" in r_lsf["stdout"] and f"{space_rel}\x00" in r_lsf["stdout"])

        # Create mixed staged + unstaged + untracked changes with Unicode/spaces
        (repo / unicode_rel).write_text("unicode v2 staged\n", encoding="utf-8")
        self.run_arks(suite="R15", level="D2", personality="git", argv=["add", unicode_rel], cwd=repo, label="R15 stage Unicode edit")
        (repo / space_rel).write_text("space v2 unstaged\n", encoding="utf-8")
        (repo / untracked_rel).write_text("untracked unicode\n", encoding="utf-8")

        checks.append(
            self.run_arks(
                suite="R15",
                level="D1",
                personality="git",
                argv=["status", "--porcelain=v2", "--branch", "-z"],
                cwd=repo,
                oracle_argv=["status", "--porcelain=v2", "--branch", "-z"],
                compare_stdout=True,
                label="R15 status --porcelain=v2 --branch -z mixed Unicode/spaces",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R15",
                level="D1",
                personality="git",
                argv=["status", "--porcelain=v1", "-z"],
                cwd=repo,
                oracle_argv=["status", "--porcelain=v1", "-z"],
                compare_stdout=True,
                label="R15 status --porcelain=v1 -z mixed Unicode/spaces",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R15",
                level="D1",
                personality="git",
                argv=["diff", "--cached", "--raw", "-z"],
                cwd=repo,
                oracle_argv=["diff", "--cached", "--raw", "-z"],
                compare_stdout=True,
                label="R15 diff --cached --raw -z Unicode",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R15",
                level="D1",
                personality="git",
                argv=["diff", "--raw", "-z"],
                cwd=repo,
                oracle_argv=["diff", "--raw", "-z"],
                compare_stdout=True,
                label="R15 diff --raw -z spaces",
            )["ok"]
        )
        checks.append(
            self.run_arks(
                suite="R15",
                level="D1",
                personality="git",
                argv=["diff", "--name-only", "-z"],
                cwd=repo,
                oracle_argv=["diff", "--name-only", "-z"],
                compare_stdout=True,
                label="R15 diff --name-only -z spaces",
            )["ok"]
        )

        # Clean mixed state into a commit
        self.run_arks(suite="R15", level="D2", personality="git", argv=["add", "-A"], cwd=repo, label="R15 add -A Unicode/spaces")
        self.run_arks(suite="R15", level="D2", personality="git", argv=["commit", "-m", "chore(r15): commit Unicode/space edits"], cwd=repo, env=env, label="R15 commit mixed edits")

        # 3. Symlinks (120000 mode): add, commit, ls-tree, retarget detection, restore without dereferencing
        sym_path = repo / "link_to_readme"
        os.symlink("README.md", sym_path)
        self.run_arks(suite="R15", level="D2", personality="git", argv=["add", "link_to_readme"], cwd=repo, label="R15 add symlink")
        self.run_arks(suite="R15", level="D2", personality="git", argv=["commit", "-m", "feat(r15): add relative symlink"], cwd=repo, env=env, label="R15 commit symlink")

        r_sym_tree = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["ls-tree", "HEAD", "link_to_readme"],
            cwd=repo,
            oracle_argv=["ls-tree", "HEAD", "link_to_readme"],
            compare_stdout=True,
            label="R15 ls-tree symlink 120000 mode",
        )
        sym_tree_ok = r_sym_tree["ok"] and r_sym_tree["stdout"].startswith("120000 blob ")
        if r_sym_tree["ok"] and not sym_tree_ok:
            self.record_friction(
                suite="R15",
                level="D2",
                severity="P1",
                title="R15 add/commit did not record symlink as 120000 tree entry",
                argv=["ls-tree", "HEAD", "link_to_readme"],
                detail=f"ls-tree={r_sym_tree['stdout']!r}",
            )
        checks.append(sym_tree_ok)

        sym_path.unlink()
        os.symlink(space_rel, sym_path)
        r_sym_st = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["status", "--porcelain=v1"],
            cwd=repo,
            oracle_argv=["status", "--porcelain=v1"],
            compare_stdout=True,
            label="R15 status detects retargeted symlink",
        )
        r_sym_res = self.run_arks(
            suite="R15",
            level="D2",
            personality="git",
            argv=["restore", "link_to_readme"],
            cwd=repo,
            label="R15 restore retargeted symlink",
        )
        sym_restored_ok = (
            r_sym_st["ok"]
            and r_sym_res["ok"]
            and sym_path.is_symlink()
            and os.readlink(sym_path) == "README.md"
        )
        if r_sym_st["ok"] and r_sym_res["ok"] and not sym_restored_ok:
            self.record_friction(
                suite="R15",
                level="D2",
                severity="P1",
                title="R15 restore dereferenced or failed to restore symlink target",
                argv=["restore", "link_to_readme"],
                detail=f"is_symlink={sym_path.is_symlink()}",
            )
        checks.append(sym_restored_ok)

        # 4. Executable mode bits (100755 -> update-index --chmod=-x -> 100644 + filemode status detection)
        script_path = repo / "run.sh"
        script_path.write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
        if os.name != "nt":
            os.chmod(script_path, 0o755)
        self.run_arks(suite="R15", level="D2", personality="git", argv=["add", "run.sh"], cwd=repo, label="R15 add executable run.sh")
        if os.name == "nt":
            self.run_arks(suite="R15", level="D2", personality="git", argv=["update-index", "--chmod=+x", "run.sh"], cwd=repo, label="R15 chmod=+x run.sh")
        self.run_arks(suite="R15", level="D2", personality="git", argv=["commit", "-m", "feat(r15): add executable script"], cwd=repo, env=env, label="R15 commit executable run.sh")

        r_exec_tree = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["ls-tree", "HEAD", "run.sh"],
            cwd=repo,
            oracle_argv=["ls-tree", "HEAD", "run.sh"],
            compare_stdout=True,
            label="R15 ls-tree executable 100755 mode",
        )
        checks.append(r_exec_tree["ok"] and r_exec_tree["stdout"].startswith("100755 blob "))

        r_chmod = self.run_arks(
            suite="R15",
            level="D2",
            personality="git",
            argv=["update-index", "--chmod=-x", "run.sh"],
            cwd=repo,
            label="R15 update-index --chmod=-x run.sh",
        )
        self.run_arks(suite="R15", level="D2", personality="git", argv=["commit", "-m", "chore(r15): drop executable bit"], cwd=repo, env=env, label="R15 commit chmod=-x")
        r_noexec_tree = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["ls-tree", "HEAD", "run.sh"],
            cwd=repo,
            oracle_argv=["ls-tree", "HEAD", "run.sh"],
            compare_stdout=True,
            label="R15 ls-tree non-executable 100644 mode",
        )
        checks.append(r_chmod["ok"] and r_noexec_tree["ok"] and r_noexec_tree["stdout"].startswith("100644 blob "))

        if os.name != "nt":
            # Worktree run.sh is still 0755 while index/HEAD is 100644: status MUST detect mode diff (core.fileMode=true)
            r_mode_st = self.run_arks(
                suite="R15",
                level="D1",
                personality="git",
                argv=["status", "--porcelain=v1", "run.sh"],
                cwd=repo,
                oracle_argv=["status", "--porcelain=v1", "run.sh"],
                compare_stdout=True,
                label="R15 status detects worktree filemode diff (0755 vs 100644)",
            )
            checks.append(r_mode_st["ok"] and " M run.sh" in r_mode_st["stdout"])
            os.chmod(script_path, 0o644)

        # 5. CRLF & .gitattributes (text=auto, eol=crlf, eol=lf, binary)
        (repo / ".gitattributes").write_text(
            "* text=auto\n*.win text eol=crlf\n*.lf text eol=lf\n*.bin binary\n",
            encoding="utf-8",
        )
        win_path = repo / "sample.win"
        lf_path = repo / "sample.lf"
        bin_path = repo / "sample.bin"
        bin_payload = b"\x00\x01\r\n\xff\xfe"
        win_path.write_bytes(b"win1\r\nwin2\r\n")
        lf_path.write_bytes(b"lf1\r\nlf2\r\n")
        bin_path.write_bytes(bin_payload)

        self.run_arks(
            suite="R15",
            level="D2",
            personality="git",
            argv=["add", ".gitattributes", "sample.win", "sample.lf", "sample.bin"],
            cwd=repo,
            label="R15 add .gitattributes and CRLF/binary fixtures",
        )
        self.run_arks(
            suite="R15",
            level="D2",
            personality="git",
            argv=["commit", "-m", "feat(r15): add gitattributes CRLF and binary fixtures"],
            cwd=repo,
            env=env,
            label="R15 commit gitattributes fixtures",
        )

        # Verify stored blobs via raw stock git cat-file (text normalized to LF; binary byte-exact)
        lf_blob = subprocess.run(
            ["git", "cat-file", "-p", "HEAD:sample.lf"], cwd=str(repo), capture_output=True, timeout=30
        ).stdout
        win_blob = subprocess.run(
            ["git", "cat-file", "-p", "HEAD:sample.win"], cwd=str(repo), capture_output=True, timeout=30
        ).stdout
        bin_blob = subprocess.run(
            ["git", "cat-file", "-p", "HEAD:sample.bin"], cwd=str(repo), capture_output=True, timeout=30
        ).stdout
        r_attr_st = self.run_arks(
            suite="R15",
            level="D1",
            personality="git",
            argv=["status", "--porcelain=v1"],
            cwd=repo,
            oracle_argv=["status", "--porcelain=v1"],
            compare_stdout=True,
            label="R15 clean status after gitattributes commit",
        )
        attr_store_ok = (
            lf_blob == b"lf1\nlf2\n"
            and win_blob == b"win1\nwin2\n"
            and bin_blob == bin_payload
            and r_attr_st["ok"]
            and r_attr_st["stdout"].strip() == ""
        )
        if not attr_store_ok:
            self.record_friction(
                suite="R15",
                level="D2",
                severity="P1",
                title="R15 .gitattributes checkin normalization or binary preservation mismatch",
                argv=["add", ".gitattributes", "sample.win", "sample.lf", "sample.bin"],
                detail=(
                    f"lf_blob={lf_blob!r} win_blob={win_blob!r} "
                    f"bin_exact={bin_blob == bin_payload} status={r_attr_st['stdout']!r}"
                ),
            )
        checks.append(attr_store_ok)

        # Delete and checkout/restore to verify checkout eol=crlf / eol=lf / binary materialization
        for p in (win_path, lf_path, bin_path):
            p.unlink()
        r_attr_co = self.run_arks(
            suite="R15",
            level="D2",
            personality="git",
            argv=["checkout", "--", "sample.win", "sample.lf", "sample.bin"],
            cwd=repo,
            label="R15 checkout CRLF/LF/binary per .gitattributes",
        )
        win_out = win_path.read_bytes() if win_path.is_file() else b""
        lf_out = lf_path.read_bytes() if lf_path.is_file() else b""
        bin_out = bin_path.read_bytes() if bin_path.is_file() else b""
        attr_co_ok = (
            r_attr_co["ok"]
            and win_out == b"win1\r\nwin2\r\n"
            and lf_out == b"lf1\nlf2\n"
            and bin_out == bin_payload
        )
        if r_attr_co["ok"] and not attr_co_ok:
            self.record_friction(
                suite="R15",
                level="D2",
                severity="P1",
                title="R15 checkout -- did not apply .gitattributes eol=crlf/eol=lf/binary",
                argv=["checkout", "--", "sample.win", "sample.lf", "sample.bin"],
                detail=f"win_out={win_out!r} lf_out={lf_out!r} bin_exact={bin_out == bin_payload}",
            )
        checks.append(attr_co_ok)

        # 6. External stock-git integrity oracle
        checks.append(self.run_fsck_oracle("R15", repo, "R15 IDE -z, Unicode, symlinks, exec bits & CRLF"))
        return {"passed": sum(checks), "total": len(checks)}

    # ------------------------------------------------------------------
    # Pack E (Cycle 6): R16 (Config includeIf, .gitignore, Rebase -i/--autosquash,
    # range-diff, .mailmap, worktree/submodule ops) & R17 (Hooks, Stash, Webhook E2E,
    # migrate, maintenance)
    # ------------------------------------------------------------------
    def suite_r16(self) -> dict[str, Any]:
        checks: list[bool] = []
        base_env = self._owner_env()
        r16_home = self.tmp_root / "r16-home"
        r16_home.mkdir(parents=True, exist_ok=True)
        work_root = self.tmp_root / "r16-work"
        other_root = self.tmp_root / "r16-other"
        work_repo = work_root / "repo"
        other_repo = other_root / "repo"
        work_repo.mkdir(parents=True, exist_ok=True)
        other_repo.mkdir(parents=True, exist_ok=True)

        # Write isolated global config with [include] + [includeIf gitdir / gitdir/i / onbranch]
        inc_base = r16_home / "inc-base.gitconfig"
        inc_work = r16_home / "inc-work.gitconfig"
        inc_icase = r16_home / "inc-icase.gitconfig"
        inc_branch = r16_home / "inc-branch.gitconfig"
        inc_base.write_text("[custom]\n\tincval = from-base-include\n", encoding="utf-8")
        inc_work.write_text(
            "[user]\n\temail = work-include@example.invalid\n[custom]\n\torg = acme-work\n",
            encoding="utf-8",
        )
        inc_icase.write_text("[custom]\n\ticase = matched-upper\n", encoding="utf-8")
        inc_branch.write_text("[custom]\n\tbranchtag = feat-active\n", encoding="utf-8")

        work_dir_posix = work_root.resolve().as_posix().rstrip("/") + "/"
        work_dir_upper = work_dir_posix.upper()
        global_cfg = r16_home / ".gitconfig"
        global_cfg.write_text(
            "\n".join(
                [
                    "[user]",
                    "\tname = R16 Base",
                    "\temail = base@example.invalid",
                    "[include]",
                    f"\tpath = {inc_base.resolve().as_posix()}",
                    f'[includeIf "gitdir:{work_dir_posix}"]',
                    f"\tpath = {inc_work.resolve().as_posix()}",
                    f'[includeIf "gitdir/i:{work_dir_upper}"]',
                    f"\tpath = {inc_icase.resolve().as_posix()}",
                    '[includeIf "onbranch:feature/"]',
                    f"\tpath = {inc_branch.resolve().as_posix()}",
                    "",
                ]
            ),
            encoding="utf-8",
        )
        cfg_env = {
            **base_env,
            "HOME": str(r16_home),
            "GIT_CONFIG_GLOBAL": str(global_cfg),
            "GIT_CONFIG_NOSYSTEM": "1",
        }

        for rdir, lbl in ((work_repo, "work"), (other_repo, "other")):
            self.run_arks(
                suite="R16",
                level="D2",
                personality="git",
                argv=["init", "-q", "-b", "main"],
                cwd=rdir,
                env=cfg_env,
                label=f"R16 init {lbl} repo",
            )

        # 1. Unconditional [include]
        r_inc = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["config", "--get", "custom.incval"],
            cwd=work_repo,
            env=cfg_env,
            oracle_argv=["config", "--get", "custom.incval"],
            compare_stdout=True,
            label="R16 config [include] unconditional path",
        )
        checks.append(r_inc["ok"] and r_inc["stdout"].strip() == "from-base-include")

        # 2. [includeIf "gitdir:..."] match inside work_repo & non-match inside other_repo
        r_gd_email = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["config", "--get", "user.email"],
            cwd=work_repo,
            env=cfg_env,
            oracle_argv=["config", "--get", "user.email"],
            compare_stdout=True,
            label="R16 config [includeIf gitdir:] match user.email",
        )
        r_gd_other = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["config", "--get", "user.email"],
            cwd=other_repo,
            env=cfg_env,
            oracle_argv=["config", "--get", "user.email"],
            compare_stdout=True,
            label="R16 config [includeIf gitdir:] non-match isolation",
        )
        checks.append(
            r_gd_email["ok"]
            and r_gd_email["stdout"].strip() == "work-include@example.invalid"
            and r_gd_other["ok"]
            and r_gd_other["stdout"].strip() == "base@example.invalid"
        )

        # 3. [includeIf "gitdir/i:..."] case-insensitive match
        r_gdi = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["config", "--get", "custom.icase"],
            cwd=work_repo,
            env=cfg_env,
            oracle_argv=["config", "--get", "custom.icase"],
            compare_stdout=True,
            label="R16 config [includeIf gitdir/i:] case-insensitive match",
        )
        checks.append(r_gdi["ok"] and r_gdi["stdout"].strip() == "matched-upper")

        # 4. [includeIf "onbranch:feature/"] match on feature/demo and unset on main
        (work_repo / "seed.txt").write_text("seed\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "seed.txt"], cwd=work_repo, env=cfg_env, label="R16 add seed")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "init"], cwd=work_repo, env=cfg_env, label="R16 init commit")
        r_ob_main = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["config", "--get", "custom.branchtag"],
            cwd=work_repo,
            env=cfg_env,
            expect_rc=1,
            oracle_argv=["config", "--get", "custom.branchtag"],
            label="R16 config [includeIf onbranch:] unset on main",
        )
        self.run_arks(
            suite="R16",
            level="D2",
            personality="git",
            argv=["checkout", "-q", "-b", "feature/demo"],
            cwd=work_repo,
            env=cfg_env,
            label="R16 checkout feature/demo",
        )
        r_ob_feat = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["config", "--get", "custom.branchtag"],
            cwd=work_repo,
            env=cfg_env,
            oracle_argv=["config", "--get", "custom.branchtag"],
            compare_stdout=True,
            label="R16 config [includeIf onbranch:feature/] active",
        )
        self.run_arks(
            suite="R16",
            level="D2",
            personality="git",
            argv=["checkout", "-q", "main"],
            cwd=work_repo,
            env=cfg_env,
            label="R16 return to main",
        )
        checks.append(r_ob_main["ok"] and r_ob_feat["ok"] and r_ob_feat["stdout"].strip() == "feat-active")

        # 5. config --show-origin --show-scope --get custom.org
        r_origin = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["config", "--show-origin", "--show-scope", "--get", "custom.org"],
            cwd=work_repo,
            env=cfg_env,
            oracle_argv=["config", "--show-origin", "--show-scope", "--get", "custom.org"],
            label="R16 config --show-origin --show-scope on includeIf key",
        )
        origin_ok = (
            r_origin["ok"]
            and "global" in r_origin["stdout"]
            and "inc-work.gitconfig" in r_origin["stdout"]
            and "acme-work" in r_origin["stdout"]
        )
        if r_origin["ok"] and not origin_ok:
            self.record_friction(
                suite="R16",
                level="D1",
                severity="P1",
                title="R16 config --show-origin --show-scope output missing included file or scope",
                argv=["config", "--show-origin", "--show-scope", "--get", "custom.org"],
                detail=f"stdout={r_origin['stdout']!r}",
            )
        checks.append(origin_ok)

        # 6. Complex .gitignore precedence (negation, root anchor, dir-only, nested, info/exclude, core.excludesFile)
        ign_repo = self.tmp_root / "r16-ignore"
        ign_repo.mkdir(parents=True, exist_ok=True)
        global_ign = r16_home / "global.ignore"
        global_ign.write_text("*.globign\n", encoding="utf-8")
        ign_env = {**base_env, "HOME": str(r16_home), "GIT_CONFIG_NOSYSTEM": "1"}
        self.run_arks(suite="R16", level="D2", personality="git", argv=["init", "-q", "-b", "main"], cwd=ign_repo, env=ign_env, label="R16 init ignore repo")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["config", "core.excludesFile", str(global_ign)], cwd=ign_repo, env=ign_env, label="R16 set core.excludesFile")
        (ign_repo / ".gitignore").write_text("*.log\n!important.log\n/rootonly.txt\nbuild/\n", encoding="utf-8")
        (ign_repo / ".git" / "info" / "exclude").write_text("*.localtmp\n", encoding="utf-8")
        (ign_repo / "sub").mkdir(parents=True, exist_ok=True)
        (ign_repo / "sub" / ".gitignore").write_text("!keep.log\n", encoding="utf-8")
        (ign_repo / "build").mkdir(parents=True, exist_ok=True)
        for rel in (
            "debug.log",
            "important.log",
            "rootonly.txt",
            "sub/rootonly.txt",
            "sub/drop.log",
            "sub/keep.log",
            "build/out.o",
            "scratch.localtmp",
            "user.globign",
            "tracked.txt",
        ):
            p = ign_repo / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text("x\n", encoding="utf-8")
        r_ign_st = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["status", "--porcelain", "-uall"],
            cwd=ign_repo,
            env=ign_env,
            oracle_argv=["status", "--porcelain", "-uall"],
            compare_stdout=True,
            label="R16 complex .gitignore status oracle",
        )
        r_chk_ign = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["check-ignore", "-v", "debug.log", "important.log", "rootonly.txt", "sub/rootonly.txt", "sub/keep.log", "build/out.o", "scratch.localtmp", "user.globign"],
            cwd=ign_repo,
            env=ign_env,
            oracle_argv=["check-ignore", "-v", "debug.log", "important.log", "rootonly.txt", "sub/rootonly.txt", "sub/keep.log", "build/out.o", "scratch.localtmp", "user.globign"],
            compare_stdout=True,
            label="R16 check-ignore -v precedence",
        )
        r_chk_plain = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["check-ignore", "debug.log", "important.log", "rootonly.txt", "sub/rootonly.txt", "sub/keep.log", "build/out.o", "scratch.localtmp", "user.globign"],
            cwd=ign_repo,
            env=ign_env,
            oracle_argv=["check-ignore", "debug.log", "important.log", "rootonly.txt", "sub/rootonly.txt", "sub/keep.log", "build/out.o", "scratch.localtmp", "user.globign"],
            compare_stdout=True,
            label="R16 check-ignore negated exclusion oracle",
        )
        checks.append(r_ign_st["ok"] and r_chk_ign["ok"] and r_chk_plain["ok"])

        # 7. Interactive rebase -i (reword + squash + drop + exec) via deterministic GIT_SEQUENCE_EDITOR
        reb_repo = self.tmp_root / "r16-rebase"
        reb_repo.mkdir(parents=True, exist_ok=True)
        self.run_arks(suite="R16", level="D2", personality="git", argv=["init", "-q", "-b", "main"], cwd=reb_repo, env=ign_env, label="R16 init rebase repo")
        (reb_repo / "base.txt").write_text("base\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "base.txt"], cwd=reb_repo, env=ign_env, label="R16 rebase add base")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "base"], cwd=reb_repo, env=ign_env, label="R16 rebase base commit")
        base_oid = self._exec_measured(["git", "rev-parse", "HEAD"], cwd=reb_repo, env=ign_env)[1].strip()

        self.run_arks(suite="R16", level="D2", personality="git", argv=["checkout", "-q", "-b", "topic-i"], cwd=reb_repo, env=ign_env, label="R16 checkout topic-i")
        for fname, content, msg in (
            ("a.txt", "a1\n", "feat: one"),
            ("b.txt", "b1\n", "feat: two-squash"),
            ("drop.txt", "dropme\n", "chore: drop-me"),
        ):
            (reb_repo / fname).write_text(content, encoding="utf-8")
            self.run_arks(suite="R16", level="D2", personality="git", argv=["add", fname], cwd=reb_repo, env=ign_env, label=f"R16 add {fname}")
            self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", msg], cwd=reb_repo, env=ign_env, label=f"R16 commit {msg}")
        orig_tip_oid = self._exec_measured(["git", "rev-parse", "HEAD"], cwd=reb_repo, env=ign_env)[1].strip()

        seq_ed = self.tmp_root / "r16-seq-editor.py"
        msg_ed = self.tmp_root / "r16-msg-editor.py"
        exec_marker = self.tmp_root / "r16-exec-ran.txt"
        py_exe = pathlib.Path(sys.executable).as_posix()
        exec_line = (
            f'exec "{py_exe}" -c "import pathlib; pathlib.Path(\'{exec_marker.as_posix()}\').touch()"'
            if os.name == "nt"
            else f"exec touch {exec_marker.as_posix()}"
        )
        seq_ed.write_text(
            "\n".join(
                [
                    "#!/usr/bin/env python3",
                    "import pathlib, sys",
                    "p = pathlib.Path(sys.argv[1])",
                    "out = []",
                    "for ln in p.read_text(encoding='utf-8').splitlines():",
                    "    if 'feat: one' in ln:",
                    "        out.append(ln.replace('pick ', 'reword ', 1))",
                    f"        out.append({exec_line!r})",
                    "    elif 'feat: two-squash' in ln:",
                    "        out.append(ln.replace('pick ', 'squash ', 1))",
                    "    elif 'chore: drop-me' in ln:",
                    "        out.append(ln.replace('pick ', 'drop ', 1))",
                    "    else:",
                    "        out.append(ln)",
                    "p.write_text('\\n'.join(out) + '\\n', encoding='utf-8')",
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        msg_ed.write_text(
            "\n".join(
                [
                    "#!/usr/bin/env python3",
                    "import pathlib, sys",
                    "p = pathlib.Path(sys.argv[1])",
                    "txt = p.read_text(encoding='utf-8')",
                    "if 'feat: one' in txt and 'feat: two-squash' not in txt:",
                    "    p.write_text('feat: one-reworded\\n', encoding='utf-8')",
                    "elif 'feat: two-squash' in txt:",
                    "    p.write_text('feat: combined-one-and-two\\n', encoding='utf-8')",
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        seq_ed.chmod(0o755)
        msg_ed.chmod(0o755)
        rebi_env = {
            **ign_env,
            "GIT_SEQUENCE_EDITOR": f'"{py_exe}" "{seq_ed.as_posix()}"',
            "GIT_EDITOR": f'"{py_exe}" "{msg_ed.as_posix()}"',
        }
        r_rebi = self.run_arks(
            suite="R16",
            level="D2",
            personality="git",
            argv=["rebase", "-i", base_oid],
            cwd=reb_repo,
            env=rebi_env,
            label="R16 rebase -i reword+squash+drop+exec",
        )
        rebi_subj = self._exec_measured(["git", "log", "--format=%s", f"{base_oid}..HEAD"], cwd=reb_repo, env=ign_env)[1].strip().splitlines()
        rebi_ok = (
            r_rebi["ok"]
            and rebi_subj == ["feat: combined-one-and-two"]
            and (reb_repo / "a.txt").is_file()
            and (reb_repo / "b.txt").is_file()
            and not (reb_repo / "drop.txt").exists()
            and exec_marker.is_file()
        )
        if r_rebi["ok"] and not rebi_ok:
            self.record_friction(
                suite="R16",
                level="D2",
                severity="P1",
                title="R16 rebase -i (reword/squash/drop/exec) produced unexpected result",
                argv=["rebase", "-i", base_oid],
                detail=f"subjects={rebi_subj} exec={exec_marker.is_file()} drop_exists={(reb_repo / 'drop.txt').exists()}",
            )
        checks.append(rebi_ok)

        # 8. rebase -i --autosquash (fixup! + squash! auto-reordering with GIT_SEQUENCE_EDITOR=true)
        self.run_arks(suite="R16", level="D2", personality="git", argv=["checkout", "-q", "-b", "topic-as", "main"], cwd=reb_repo, env=ign_env, label="R16 checkout topic-as")
        for fname, content, msg in (
            ("alpha.txt", "alpha-v1\n", "feat: alpha"),
            ("beta.txt", "beta-v1\n", "feat: beta"),
            ("alpha.txt", "alpha-v2\n", "fixup! feat: alpha"),
            ("beta.txt", "beta-v2\n", "squash! feat: beta"),
        ):
            (reb_repo / fname).write_text(content, encoding="utf-8")
            self.run_arks(suite="R16", level="D2", personality="git", argv=["add", fname], cwd=reb_repo, env=ign_env, label=f"R16 autosquash add {fname}")
            self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", msg], cwd=reb_repo, env=ign_env, label=f"R16 autosquash commit {msg}")
        as_env = {**ign_env, "GIT_SEQUENCE_EDITOR": "true", "GIT_EDITOR": "true"}
        r_as = self.run_arks(
            suite="R16",
            level="D2",
            personality="git",
            argv=["rebase", "-i", "--autosquash", "main"],
            cwd=reb_repo,
            env=as_env,
            label="R16 rebase -i --autosquash fixup! and squash!",
        )
        as_subjs = self._exec_measured(["git", "log", "--reverse", "--format=%s", "main..HEAD"], cwd=reb_repo, env=ign_env)[1].strip().splitlines()
        as_alpha = (reb_repo / "alpha.txt").read_text(encoding="utf-8") if (reb_repo / "alpha.txt").is_file() else ""
        as_beta = (reb_repo / "beta.txt").read_text(encoding="utf-8") if (reb_repo / "beta.txt").is_file() else ""
        as_ok = (
            r_as["ok"]
            and len(as_subjs) == 2
            and as_subjs[0] == "feat: alpha"
            and as_subjs[1] == "feat: beta"
            and as_alpha == "alpha-v2\n"
            and as_beta == "beta-v2\n"
        )
        if r_as["ok"] and not as_ok:
            self.record_friction(
                suite="R16",
                level="D2",
                severity="P1",
                title="R16 rebase -i --autosquash did not reorder/fold fixup! and squash! commits",
                argv=["rebase", "-i", "--autosquash", "main"],
                detail=f"subjects={as_subjs} alpha={as_alpha!r} beta={as_beta!r}",
            )
        checks.append(as_ok)

        # 9. rebase --onto <newbase> <oldbase> <branch>
        self.run_arks(suite="R16", level="D2", personality="git", argv=["checkout", "-q", "-b", "newbase", "main"], cwd=reb_repo, env=ign_env, label="R16 checkout newbase")
        (reb_repo / "nb.txt").write_text("nb\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "nb.txt"], cwd=reb_repo, env=ign_env, label="R16 add nb.txt")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "newbase commit"], cwd=reb_repo, env=ign_env, label="R16 commit newbase")

        self.run_arks(suite="R16", level="D2", personality="git", argv=["checkout", "-q", "-b", "oldparent", "main"], cwd=reb_repo, env=ign_env, label="R16 checkout oldparent")
        (reb_repo / "oldp.txt").write_text("oldp\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "oldp.txt"], cwd=reb_repo, env=ign_env, label="R16 add oldp.txt")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "oldparent commit"], cwd=reb_repo, env=ign_env, label="R16 commit oldparent")

        self.run_arks(suite="R16", level="D2", personality="git", argv=["checkout", "-q", "-b", "child-onto"], cwd=reb_repo, env=ign_env, label="R16 checkout child-onto")
        (reb_repo / "child.txt").write_text("child\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "child.txt"], cwd=reb_repo, env=ign_env, label="R16 add child.txt")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "child commit"], cwd=reb_repo, env=ign_env, label="R16 commit child")

        r_onto = self.run_arks(
            suite="R16",
            level="D2",
            personality="git",
            argv=["rebase", "--onto", "newbase", "oldparent", "child-onto"],
            cwd=reb_repo,
            env=ign_env,
            label="R16 rebase --onto transplant",
        )
        onto_ok = (
            r_onto["ok"]
            and (reb_repo / "nb.txt").is_file()
            and (reb_repo / "child.txt").is_file()
            and not (reb_repo / "oldp.txt").exists()
        )
        if r_onto["ok"] and not onto_ok:
            self.record_friction(
                suite="R16",
                level="D2",
                severity="P1",
                title="R16 rebase --onto tree mismatch",
                argv=["rebase", "--onto", "newbase", "oldparent", "child-onto"],
                detail=f"nb={(reb_repo / 'nb.txt').is_file()} child={(reb_repo / 'child.txt').is_file()} oldp={(reb_repo / 'oldp.txt').exists()}",
            )
        checks.append(onto_ok)

        # 10. rebase --update-refs on stacked branches
        self.run_arks(suite="R16", level="D2", personality="git", argv=["checkout", "-q", "-b", "stack-a", "main"], cwd=reb_repo, env=ign_env, label="R16 checkout stack-a")
        (reb_repo / "sa.txt").write_text("sa\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "sa.txt"], cwd=reb_repo, env=ign_env, label="R16 add sa.txt")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "stack a"], cwd=reb_repo, env=ign_env, label="R16 commit stack-a")
        old_sa_oid = self._exec_measured(["git", "rev-parse", "stack-a"], cwd=reb_repo, env=ign_env)[1].strip()

        self.run_arks(suite="R16", level="D2", personality="git", argv=["checkout", "-q", "-b", "stack-b"], cwd=reb_repo, env=ign_env, label="R16 checkout stack-b")
        (reb_repo / "sb.txt").write_text("sb\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "sb.txt"], cwd=reb_repo, env=ign_env, label="R16 add sb.txt")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "stack b"], cwd=reb_repo, env=ign_env, label="R16 commit stack-b")

        r_uprefs = self.run_arks(
            suite="R16",
            level="D2",
            personality="git",
            argv=["rebase", "--update-refs", "newbase"],
            cwd=reb_repo,
            env=ign_env,
            label="R16 rebase --update-refs",
        )
        new_sa_oid = self._exec_measured(["git", "rev-parse", "stack-a"], cwd=reb_repo, env=ign_env)[1].strip()
        sb_parent = self._exec_measured(["git", "rev-parse", "stack-b^"], cwd=reb_repo, env=ign_env)[1].strip()
        uprefs_ok = r_uprefs["ok"] and new_sa_oid != old_sa_oid and new_sa_oid == sb_parent
        if r_uprefs["ok"] and not uprefs_ok:
            self.record_friction(
                suite="R16",
                level="D2",
                severity="P1",
                title="R16 rebase --update-refs did not advance intermediate branch ref",
                argv=["rebase", "--update-refs", "newbase"],
                detail=f"old_sa={old_sa_oid[:8]} new_sa={new_sa_oid[:8]} sb_parent={sb_parent[:8]}",
            )
        checks.append(uprefs_ok)

        # 11. range-diff comparing original topic-i series vs rebased topic-i
        r_rd = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["range-diff", f"{base_oid}..{orig_tip_oid}", f"{base_oid}..topic-i"],
            cwd=reb_repo,
            env=ign_env,
            oracle_argv=["range-diff", f"{base_oid}..{orig_tip_oid}", f"{base_oid}..topic-i"],
            label="R16 range-diff original vs rebased series",
        )
        rd_ok = r_rd["ok"] and bool(r_rd["stdout"].strip()) and ("combined-one-and-two" in r_rd["stdout"] or "feat: one" in r_rd["stdout"])
        checks.append(rd_ok)

        # 12. .mailmap canonical author mapping (check-mailmap, shortlog -sne, log --use-mailmap)
        mm_repo = self.tmp_root / "r16-mailmap"
        mm_repo.mkdir(parents=True, exist_ok=True)
        self.run_arks(suite="R16", level="D2", personality="git", argv=["init", "-q", "-b", "main"], cwd=mm_repo, env=ign_env, label="R16 init mailmap repo")
        alias_env = {
            **ign_env,
            "GIT_AUTHOR_NAME": "Old Alias",
            "GIT_AUTHOR_EMAIL": "old@example.invalid",
            "GIT_COMMITTER_NAME": "Old Alias",
            "GIT_COMMITTER_EMAIL": "old@example.invalid",
        }
        (mm_repo / "m.txt").write_text("hi\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "m.txt"], cwd=mm_repo, env=alias_env, label="R16 add m.txt")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "alias commit"], cwd=mm_repo, env=alias_env, label="R16 alias commit")
        (mm_repo / ".mailmap").write_text("Canonical Dev <canon@example.invalid> Old Alias <old@example.invalid>\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", ".mailmap"], cwd=mm_repo, env=ign_env, label="R16 add .mailmap")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "add mailmap"], cwd=mm_repo, env=ign_env, label="R16 commit .mailmap")

        r_cmm = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["check-mailmap", "Old Alias <old@example.invalid>"],
            cwd=mm_repo,
            env=ign_env,
            oracle_argv=["check-mailmap", "Old Alias <old@example.invalid>"],
            compare_stdout=True,
            label="R16 check-mailmap canonical mapping",
        )
        r_lmm = self.run_arks(
            suite="R16",
            level="D1",
            personality="git",
            argv=["log", "--use-mailmap", "--format=%aN <%aE>", "-n", "1", "HEAD~1"],
            cwd=mm_repo,
            env=ign_env,
            oracle_argv=["log", "--use-mailmap", "--format=%aN <%aE>", "-n", "1", "HEAD~1"],
            compare_stdout=True,
            label="R16 log --use-mailmap canonical author",
        )
        checks.append(
            r_cmm["ok"]
            and r_lmm["ok"]
            and "Canonical Dev <canon@example.invalid>" in r_cmm["stdout"]
            and "Canonical Dev <canon@example.invalid>" in r_lmm["stdout"]
        )

        # 13. worktree lock / unlock / move / repair
        wt_a = self.tmp_root / "r16-wt-a"
        wt_b = self.tmp_root / "r16-wt-b"
        self.run_arks(suite="R16", level="D2", personality="git", argv=["worktree", "add", "-q", "-b", "wt-ops", str(wt_a)], cwd=mm_repo, env=ign_env, label="R16 worktree add")
        r_wt_lock = self.run_arks(suite="R16", level="D2", personality="git", argv=["worktree", "lock", "--reason", "r16-hold", str(wt_a)], cwd=mm_repo, env=ign_env, label="R16 worktree lock")
        r_wt_rm_locked = self.run_arks(suite="R16", level="D2", personality="git", argv=["worktree", "remove", str(wt_a)], cwd=mm_repo, env=ign_env, expect_rc=128, label="R16 worktree remove refused when locked")
        r_wt_unlock = self.run_arks(suite="R16", level="D2", personality="git", argv=["worktree", "unlock", str(wt_a)], cwd=mm_repo, env=ign_env, label="R16 worktree unlock")
        r_wt_move = self.run_arks(suite="R16", level="D2", personality="git", argv=["worktree", "move", str(wt_a), str(wt_b)], cwd=mm_repo, env=ign_env, label="R16 worktree move")
        r_wt_repair = self.run_arks(suite="R16", level="D2", personality="git", argv=["worktree", "repair", str(wt_b)], cwd=mm_repo, env=ign_env, label="R16 worktree repair")
        r_wt_rm = self.run_arks(suite="R16", level="D2", personality="git", argv=["worktree", "remove", str(wt_b)], cwd=mm_repo, env=ign_env, label="R16 worktree remove after move")
        wt_ops_ok = (
            r_wt_lock["ok"]
            and r_wt_rm_locked["rc"] != 0
            and r_wt_unlock["ok"]
            and r_wt_move["ok"]
            and r_wt_repair["ok"]
            and r_wt_rm["ok"]
            and not wt_b.exists()
        )
        checks.append(wt_ops_ok)

        # 14. submodule sync & deinit
        sub_up1 = self.tmp_root / "r16-sub-up1"
        sub_up2 = self.tmp_root / "r16-sub-up2"
        sub_super = self.tmp_root / "r16-sub-super"
        for d in (sub_up1, sub_super):
            d.mkdir(parents=True, exist_ok=True)
        self.run_arks(suite="R16", level="D2", personality="git", argv=["init", "-q", "-b", "main"], cwd=sub_up1, env=ign_env, label="R16 init submodule upstream")
        (sub_up1 / "lib.txt").write_text("v1\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "lib.txt"], cwd=sub_up1, env=ign_env, label="R16 sub add")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "sub v1"], cwd=sub_up1, env=ign_env, label="R16 sub commit")
        shutil.copytree(sub_up1, sub_up2)

        self.run_arks(suite="R16", level="D2", personality="git", argv=["init", "-q", "-b", "main"], cwd=sub_super, env=ign_env, label="R16 init superproject")
        (sub_super / "root.txt").write_text("root\n", encoding="utf-8")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["add", "root.txt"], cwd=sub_super, env=ign_env, label="R16 super add")
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "super init"], cwd=sub_super, env=ign_env, label="R16 super commit")
        r_sm_add = self.run_arks(
            suite="R16",
            level="D2",
            personality="git",
            argv=["-c", "protocol.file.allow=always", "submodule", "add", str(sub_up1), "deps/lib"],
            cwd=sub_super,
            env=ign_env,
            label="R16 submodule add",
        )
        self.run_arks(suite="R16", level="D2", personality="git", argv=["commit", "-q", "-m", "add submodule"], cwd=sub_super, env=ign_env, label="R16 commit submodule")
        gm = sub_super / ".gitmodules"
        gm_text = gm.read_text(encoding="utf-8")
        gm_text = (
            gm_text.replace(str(sub_up1).replace("\\", "\\\\"), str(sub_up2).replace("\\", "\\\\"))
            .replace(str(sub_up1), str(sub_up2))
            .replace(sub_up1.as_posix(), sub_up2.as_posix())
        )
        gm.write_text(gm_text, encoding="utf-8")
        r_sm_sync = self.run_arks(suite="R16", level="D2", personality="git", argv=["submodule", "sync"], cwd=sub_super, env=ign_env, label="R16 submodule sync")
        cfg_url = self._exec_measured(["git", "config", "--get", "submodule.deps/lib.url"], cwd=sub_super, env=ign_env)[1].strip()
        r_sm_deinit = self.run_arks(suite="R16", level="D2", personality="git", argv=["submodule", "deinit", "-f", "deps/lib"], cwd=sub_super, env=ign_env, label="R16 submodule deinit")
        rc_url_after, _, _, _, _ = self._exec_measured(["git", "config", "--get", "submodule.deps/lib.url"], cwd=sub_super, env=ign_env)
        sm_ok = r_sm_add["ok"] and r_sm_sync["ok"] and cfg_url == str(sub_up2) and r_sm_deinit["ok"] and rc_url_after != 0
        if (r_sm_sync["ok"] and r_sm_deinit["ok"]) and not sm_ok:
            self.record_friction(
                suite="R16",
                level="D2",
                severity="P1",
                title="R16 submodule sync/deinit did not update or clear submodule config",
                argv=["submodule", "sync / deinit"],
                detail=f"cfg_url={cfg_url!r} expected={str(sub_up2)!r} rc_after={rc_url_after}",
            )
        checks.append(sm_ok)

        # 15. External stock-git integrity oracle across R16 repos
        checks.append(
            self.run_fsck_oracle("R16", reb_repo, "R16 rebase/range-diff repo")
            and self.run_fsck_oracle("R16", mm_repo, "R16 mailmap/worktree repo")
            and self.run_fsck_oracle("R16", sub_super, "R16 submodule superproject")
        )
        return {"passed": sum(checks), "total": len(checks)}

    def suite_r17(self) -> dict[str, Any]:
        checks: list[bool] = []
        base_env = self._owner_env()
        r17_home = self.tmp_root / "r17-home"
        r17_home.mkdir(parents=True, exist_ok=True)
        env = {**base_env, "HOME": str(r17_home), "GIT_CONFIG_NOSYSTEM": "1"}

        repo = self.tmp_root / "r17-hooks"
        bare = self.tmp_root / "r17-bare.git"
        hooks_dir = self.tmp_root / "r17-hooks-bin"
        repo.mkdir(parents=True, exist_ok=True)
        bare.mkdir(parents=True, exist_ok=True)
        hooks_dir.mkdir(parents=True, exist_ok=True)

        self.run_arks(suite="R17", level="D2", personality="git", argv=["init", "-q", "-b", "main"], cwd=repo, env=env, label="R17 init hooks repo")
        self.run_arks(suite="R17", level="D2", personality="git", argv=["init", "-q", "--bare", "-b", "main"], cwd=bare, env=env, label="R17 init bare remote")
        self.run_arks(suite="R17", level="D2", personality="git", argv=["remote", "add", "origin", str(bare)], cwd=repo, env=env, label="R17 add origin")
        self.run_arks(suite="R17", level="D2", personality="git", argv=["config", "core.hooksPath", str(hooks_dir)], cwd=repo, env=env, label="R17 set core.hooksPath")

        # 1. pre-commit hook reject then allow
        pc_hook = hooks_dir / "pre-commit"
        pc_marker = self.tmp_root / "r17-precommit-ok.txt"
        pc_hook.write_text("#!/bin/sh\necho 'blocked by pre-commit' >&2\nexit 1\n", encoding="utf-8")
        pc_hook.chmod(0o755)
        (repo / "h1.txt").write_text("one\n", encoding="utf-8")
        self.run_arks(suite="R17", level="D2", personality="git", argv=["add", "h1.txt"], cwd=repo, env=env, label="R17 stage h1.txt")
        r_pc_rej = self.run_arks(suite="R17", level="D2", personality="git", argv=["commit", "-m", "[R17] first"], cwd=repo, env=env, expect_rc=1, label="R17 pre-commit reject")
        pc_hook.write_text(f"#!/bin/sh\ntouch '{pc_marker.as_posix()}'\nexit 0\n", encoding="utf-8")
        pc_hook.chmod(0o755)
        r_pc_ok = self.run_arks(suite="R17", level="D2", personality="git", argv=["commit", "-m", "[R17] first"], cwd=repo, env=env, label="R17 pre-commit pass")
        checks.append(r_pc_rej["rc"] != 0 and r_pc_ok["ok"] and pc_marker.is_file())

        # 2. commit-msg hook reject missing [R17] prefix then pass
        cm_hook = hooks_dir / "commit-msg"
        cm_hook.write_text(
            "#!/bin/sh\ngrep -q '\\[R17\\]' \"$1\" || { echo 'missing [R17]' >&2; exit 1; }\n",
            encoding="utf-8",
        )
        cm_hook.chmod(0o755)
        (repo / "h2.txt").write_text("two\n", encoding="utf-8")
        self.run_arks(suite="R17", level="D2", personality="git", argv=["add", "h2.txt"], cwd=repo, env=env, label="R17 stage h2.txt")
        r_cm_rej = self.run_arks(suite="R17", level="D2", personality="git", argv=["commit", "-m", "bad subject"], cwd=repo, env=env, expect_rc=1, label="R17 commit-msg reject")
        r_cm_ok = self.run_arks(suite="R17", level="D2", personality="git", argv=["commit", "-m", "[R17] second"], cwd=repo, env=env, label="R17 commit-msg pass")
        checks.append(r_cm_rej["rc"] != 0 and r_cm_ok["ok"])

        # 3. pre-push hook reject then pass (capturing stdin)
        pp_hook = hooks_dir / "pre-push"
        pp_log = self.tmp_root / "r17-prepush-stdin.txt"
        pp_hook.write_text("#!/bin/sh\necho 'blocked by pre-push' >&2\nexit 1\n", encoding="utf-8")
        pp_hook.chmod(0o755)
        r_pp_rej = self.run_arks(suite="R17", level="D2", personality="git", argv=["push", "-u", "origin", "main"], cwd=repo, env=env, expect_rc=1, label="R17 pre-push reject")
        pp_hook.write_text(f"#!/bin/sh\ncat > '{pp_log.as_posix()}'\nexit 0\n", encoding="utf-8")
        pp_hook.chmod(0o755)
        r_pp_ok = self.run_arks(suite="R17", level="D2", personality="git", argv=["push", "-u", "origin", "main"], cwd=repo, env=env, label="R17 pre-push pass")
        pp_stdin = pp_log.read_text(encoding="utf-8") if pp_log.is_file() else ""
        pp_ok = r_pp_rej["rc"] != 0 and r_pp_ok["ok"] and "refs/heads/main" in pp_stdin
        if r_pp_ok["ok"] and not pp_ok:
            self.record_friction(
                suite="R17",
                level="D2",
                severity="P1",
                title="R17 pre-push hook did not enforce reject/pass with ref stdin",
                argv=["push", "-u", "origin", "main"],
                detail=f"rej_rc={r_pp_rej['rc']} stdin={pp_stdin!r}",
            )
        checks.append(pp_ok)

        # 4. stash push --include-untracked (-u) & stash pop
        (repo / "untracked.txt").write_text("ephemeral-untracked\n", encoding="utf-8")
        r_su = self.run_arks(suite="R17", level="D2", personality="git", argv=["stash", "push", "-u", "-m", "with-untracked"], cwd=repo, env=env, label="R17 stash push -u")
        gone_after_push = not (repo / "untracked.txt").exists()
        r_su_pop = self.run_arks(suite="R17", level="D2", personality="git", argv=["stash", "pop"], cwd=repo, env=env, label="R17 stash pop untracked")
        restored_untracked = (repo / "untracked.txt").is_file() and (repo / "untracked.txt").read_text(encoding="utf-8") == "ephemeral-untracked\n"
        su_ok = r_su["ok"] and gone_after_push and r_su_pop["ok"] and restored_untracked
        if (r_su["ok"] and r_su_pop["ok"]) and not su_ok:
            self.record_friction(
                suite="R17",
                level="D2",
                severity="P1",
                title="R17 stash push -u / pop did not round-trip untracked file",
                argv=["stash", "push", "-u"],
                detail=f"gone={gone_after_push} restored={restored_untracked}",
            )
        if (repo / "untracked.txt").exists():
            (repo / "untracked.txt").unlink()
        checks.append(su_ok)

        # 5. stash push --keep-index
        (repo / "h1.txt").write_text("staged-change\n", encoding="utf-8")
        self.run_arks(suite="R17", level="D2", personality="git", argv=["add", "h1.txt"], cwd=repo, env=env, label="R17 stage h1.txt for keep-index")
        (repo / "h2.txt").write_text("unstaged-change\n", encoding="utf-8")
        r_ski = self.run_arks(suite="R17", level="D2", personality="git", argv=["stash", "push", "--keep-index", "-m", "keep-idx"], cwd=repo, env=env, label="R17 stash push --keep-index")
        ki_h1 = (repo / "h1.txt").read_text(encoding="utf-8")
        ki_h2 = (repo / "h2.txt").read_text(encoding="utf-8")
        r_ki_st = self.run_arks(suite="R17", level="D1", personality="git", argv=["status", "--porcelain"], cwd=repo, env=env, label="R17 status after --keep-index")
        ski_ok = r_ski["ok"] and ki_h1 == "staged-change\n" and ki_h2 == "two\n" and "M  h1.txt" in r_ki_st["stdout"]
        if r_ski["ok"] and not ski_ok:
            self.record_friction(
                suite="R17",
                level="D2",
                severity="P1",
                title="R17 stash push --keep-index did not preserve staged h1.txt while reverting unstaged h2.txt",
                argv=["stash", "push", "--keep-index"],
                detail=f"h1={ki_h1!r} h2={ki_h2!r} status={r_ki_st['stdout']!r}",
            )
        # Reset staged h1.txt cleanly before stash branch test
        self.run_arks(suite="R17", level="D2", personality="git", argv=["reset", "--hard", "HEAD"], cwd=repo, env=env, label="R17 reset before stash branch")
        checks.append(ski_ok)

        # 6. stash branch <name> stash@{0}
        r_sb = self.run_arks(suite="R17", level="D2", personality="git", argv=["stash", "branch", "from-stash", "stash@{0}"], cwd=repo, env=env, label="R17 stash branch")
        cur_br = self._exec_measured(["git", "rev-parse", "--abbrev-ref", "HEAD"], cwd=repo, env=env)[1].strip()
        sb_h2 = (repo / "h2.txt").read_text(encoding="utf-8")
        sb_ok = r_sb["ok"] and cur_br == "from-stash" and sb_h2 == "unstaged-change\n"
        if r_sb["ok"] and not sb_ok:
            self.record_friction(
                suite="R17",
                level="D2",
                severity="P1",
                title="R17 stash branch did not create branch and apply stash cleanly",
                argv=["stash", "branch", "from-stash", "stash@{0}"],
                detail=f"branch={cur_br!r} h2={sb_h2!r}",
            )
        self.run_arks(suite="R17", level="D2", personality="git", argv=["reset", "--hard", "HEAD"], cwd=repo, env=env, label="R17 reset after stash branch")
        self.run_arks(suite="R17", level="D2", personality="git", argv=["checkout", "-q", "main"], cwd=repo, env=env, label="R17 checkout main")
        checks.append(sb_ok)

        # 7. arks serve --github-app-config fail-closed on missing secret/key
        bad_cfg = self.tmp_root / "r17-ghapp-bad.json"
        bad_cfg.write_text(
            json.dumps({"app_id": "12345", "private_key_file": str(self.tmp_root / "nonexistent.pem")}),
            encoding="utf-8",
        )
        r_wh_bad = self.run_arks(
            suite="R17",
            level="D3",
            personality="arks",
            argv=["serve", "--no-ssh", "--no-forge", "--listen", f"127.0.0.1:{free_port()}", "--github-app-config", str(bad_cfg), str(bare)],
            cwd=self.tmp_root,
            env=env,
            expect_rc=1,
            label="R17 serve --github-app-config fail-closed on missing secret/key",
        )
        checks.append(r_wh_bad["rc"] != 0)

        # 8-10. Live arks serve --github-app-config HMAC-SHA256 pass / 401 tampered / 400 missing hdr / duplicate dedup
        wh_key = self.tmp_root / "r17-ghapp-dummy.pem"
        wh_key.write_text("-----BEGIN PRIVATE KEY-----\ndummy-test-key\n-----END PRIVATE KEY-----\n", encoding="utf-8")
        wh_secret = "r17-dogfood-webhook-secret"
        wh_cfg = self.tmp_root / "r17-ghapp-ok.json"
        wh_cfg.write_text(
            json.dumps(
                {
                    "app_id": "99999",
                    "webhook_secret": wh_secret,
                    "private_key_file": str(wh_key),
                }
            ),
            encoding="utf-8",
        )
        wh_port = free_port()
        wh_err = self.tmp_root / "r17-serve.err"
        wh_proc = subprocess.Popen(
            [
                str(self.arks_bin),
                "serve",
                "--no-ssh",
                "--no-forge",
                "--listen",
                f"127.0.0.1:{wh_port}",
                "--github-app-config",
                str(wh_cfg),
                str(bare),
            ],
            cwd=str(self.tmp_root),
            env={**os.environ, **env, "ARKS_SERVE_CONFIG": str(self.tmp_root / "r17-serve.conf")},
            stdout=subprocess.DEVNULL,
            stderr=open(wh_err, "w", encoding="utf-8"),
            text=True,
        )
        self._bg_procs.append(wh_proc)

        def post_wh(body: bytes, hdrs: dict[str, str]) -> tuple[int, str]:
            req = urllib.request.Request(
                f"http://127.0.0.1:{wh_port}/github-app/webhook",
                data=body,
                headers={"Host": f"127.0.0.1:{wh_port}", "Content-Type": "application/json", "Connection": "close", **hdrs},
                method="POST",
            )
            try:
                with urllib.request.urlopen(req, timeout=10) as resp:
                    return resp.status, resp.read().decode("utf-8", errors="replace")
            except urllib.error.HTTPError as e:
                return e.code, e.read().decode("utf-8", errors="replace")

        wh_up = wait_port(wh_port, timeout_s=10.0)
        if not wh_up:
            self.record_friction(
                suite="R17",
                level="D3",
                severity="P1",
                title="R17 arks serve --github-app-config failed to listen",
                argv=["serve", "--github-app-config", str(wh_cfg)],
                detail=wh_err.read_text(encoding="utf-8", errors="ignore")[:300],
                personality="arks",
            )
            checks.extend([False, False, False])
        else:
            payload = json.dumps({"action": "opened", "pull_request": {"number": 17}}).encode("utf-8")
            good_sig = "sha256=" + hmac.new(wh_secret.encode("utf-8"), payload, hashlib.sha256).hexdigest()

            # 8. Valid signed webhook -> 202 accepted
            st_ok, body_ok = post_wh(
                payload,
                {"X-GitHub-Delivery": "r17-deliv-1", "X-GitHub-Event": "pull_request", "X-Hub-Signature-256": good_sig},
            )
            wh_accept_ok = st_ok == 202 and '"accepted"' in body_ok
            if not wh_accept_ok:
                self.record_friction(
                    suite="R17",
                    level="D3",
                    severity="P1",
                    title="R17 valid HMAC-SHA256 webhook did not return 202 accepted",
                    argv=["POST", "/github-app/webhook"],
                    detail=f"status={st_ok} body={body_ok!r}",
                    personality="arks",
                )
            checks.append(wh_accept_ok)

            # 9. Tampered signature -> 401, missing signature -> 401, missing delivery header -> 400
            bad_sig = "sha256=" + ("0" * 64)
            st_tamp, _ = post_wh(
                payload,
                {"X-GitHub-Delivery": "r17-deliv-2", "X-GitHub-Event": "pull_request", "X-Hub-Signature-256": bad_sig},
            )
            st_miss, _ = post_wh(
                payload,
                {"X-GitHub-Delivery": "r17-deliv-3", "X-GitHub-Event": "pull_request"},
            )
            st_hdr, _ = post_wh(payload, {"X-Hub-Signature-256": good_sig})
            wh_sec_ok = st_tamp == 401 and st_miss == 401 and st_hdr == 400
            if not wh_sec_ok:
                self.record_friction(
                    suite="R17",
                    level="D3",
                    severity="P0",
                    title="R17 webhook signature/header fail-closed enforcement failed",
                    argv=["POST", "/github-app/webhook"],
                    detail=f"tampered={st_tamp} missing_sig={st_miss} missing_hdr={st_hdr}",
                    personality="arks",
                )
            checks.append(wh_sec_ok)

            # 10. Duplicate X-GitHub-Delivery -> 202 duplicate
            st_dup, body_dup = post_wh(
                payload,
                {"X-GitHub-Delivery": "r17-deliv-1", "X-GitHub-Event": "pull_request", "X-Hub-Signature-256": good_sig},
            )
            wh_dup_ok = st_dup == 202 and '"duplicate"' in body_dup
            if not wh_dup_ok:
                self.record_friction(
                    suite="R17",
                    level="D3",
                    severity="P1",
                    title="R17 duplicate X-GitHub-Delivery was not deduplicated",
                    argv=["POST", "/github-app/webhook"],
                    detail=f"status={st_dup} body={body_dup!r}",
                    personality="arks",
                )
            checks.append(wh_dup_ok)

            wh_proc.terminate()
            try:
                wh_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                wh_proc.kill()

        # 11. arks migrate --from <export.json> --to <repo_dir> round-trip + fail-closed on corrupt JSON
        export_ok = self.tmp_root / "r17-export.json"
        export_ok.write_text(
            json.dumps(
                {
                    "issues": [{"number": 1, "title": "Imported issue", "body": "body", "state": "open"}],
                    "pull_requests": [{"number": 2, "title": "Imported PR", "state": "open", "head": "feat", "base": "main"}],
                    "releases": [{"tag_name": "v1.0.0", "name": "Release 1.0.0", "body": "notes"}],
                }
            ),
            encoding="utf-8",
        )
        export_bad = self.tmp_root / "r17-export-bad.json"
        export_bad.write_text("{not-valid-json", encoding="utf-8")
        r_mig = self.run_arks(
            suite="R17",
            level="D2",
            personality="arks",
            argv=["migrate", "--from", str(export_ok), "--to", str(repo)],
            cwd=self.tmp_root,
            env=env,
            label="R17 arks migrate valid JSON export",
        )
        r_mig_bad = self.run_arks(
            suite="R17",
            level="D2",
            personality="arks",
            argv=["migrate", "--from", str(export_bad), "--to", str(repo)],
            cwd=self.tmp_root,
            env=env,
            expect_rc=1,
            label="R17 arks migrate fail-closed on corrupt JSON",
        )
        store_json = repo / ".git" / "arks-forge" / "store.json"
        store_data = json.loads(store_json.read_text(encoding="utf-8")) if store_json.is_file() else {}
        mig_ok = (
            r_mig["ok"]
            and r_mig_bad["rc"] != 0
            and store_json.is_file()
            and len(store_data.get("issues", [])) >= 1
            and len(store_data.get("pull_requests", [])) >= 1
            and len(store_data.get("releases", [])) >= 1
        )
        if r_mig["ok"] and not mig_ok:
            self.record_friction(
                suite="R17",
                level="D2",
                severity="P1",
                title="R17 arks migrate did not persist imported issues/PRs/releases or fail closed",
                argv=["migrate", "--from", str(export_ok), "--to", str(repo)],
                detail=f"store_exists={store_json.is_file()} bad_rc={r_mig_bad['rc']} keys={sorted(store_data.keys())}",
                personality="arks",
            )
        checks.append(mig_ok)

        # 12. arks maintenance run + post-write git fsck --full --strict
        r_maint = self.run_arks(
            suite="R17",
            level="D2",
            personality="git",
            argv=["maintenance", "run", "--task=commit-graph", "--task=loose-objects", "--task=pack-refs"],
            cwd=repo,
            env=env,
            label="R17 maintenance run commit-graph+loose-objects+pack-refs",
        )
        fsck_ok = self.run_fsck_oracle("R17", repo, "R17 hooks/stash/migrate/maintenance repo") and self.run_fsck_oracle("R17", bare, "R17 bare remote")
        checks.append(r_maint["ok"] and fsck_ok)
        return {"passed": sum(checks), "total": len(checks)}

    def write_artifacts(self) -> dict[str, Any]:
        # 1. telemetry.jsonl
        tel_path = self.out_dir / "telemetry.jsonl"
        with tel_path.open("w", encoding="utf-8") as fh:
            for row in self.telemetry:
                fh.write(json.dumps(row, sort_keys=False) + "\n")

        # 2. Severity counts
        sev_counts = {"P0": 0, "P1": 0, "P2": 0, "P3": 0}
        for f in self.frictions:
            s = f["severity"]
            if s in sev_counts:
                sev_counts[s] += 1

        fallback_count = sum(1 for row in self.telemetry if row.get("fallback_used"))
        fsck_failures = sum(1 for c in self.fsck_checks if not c["ok"])

        arks_ver = self._exec_measured([str(self.arks_bin), "--version"], cwd=self.repo_root)[1].strip()
        git_ver = self._exec_measured(["git", "--version"], cwd=self.repo_root)[1].strip()
        head_sha = self._exec_measured(["git", "rev-parse", "--short", "HEAD"], cwd=self.repo_root)[1].strip()

        summary = {
            "generated_at": utc_now(),
            "wave": self.wave,
            "venue": self.venue,
            "authoritative": self.venue == "docker-cleanroom",
            "repo_head": head_sha,
            "arks_version": arks_ver,
            "oracle_git_version": git_ver,
            "suites": self.suite_results,
            "commands_recorded": len(self.telemetry),
            "fallback_used_count": fallback_count,
            "fsck_checks": self.fsck_checks,
            "fsck_failures": fsck_failures,
            "friction_counts": sev_counts,
            "frictions": self.frictions,
            "r7_benchmarks": self.r7_benchmarks,
        }
        (self.out_dir / "summary.json").write_text(
            json.dumps(summary, indent=2) + "\n", encoding="utf-8"
        )

        # 3. friction-ledger.md
        lines = [
            f"# v1.0 Dogfooding Friction Ledger ({self.wave})",
            "",
            f"- **Generated:** `{summary['generated_at']}`",
            f"- **Venue:** `{self.venue}` ({'authoritative clean-room' if summary['authoritative'] else 'advisory host'})",
            f"- **Repository HEAD:** `{head_sha}`",
            f"- **arks:** `{arks_ver}`",
            f"- **Oracle stock git:** `{git_ver}`",
            f"- **Commands recorded:** `{len(self.telemetry)}` (`fallback_used={fallback_count}`)",
            f"- **Post-write `git fsck --full --strict` failures:** `{fsck_failures}/{len(self.fsck_checks)}`",
            f"- **Friction counts:** `P0={sev_counts['P0']}`, `P1={sev_counts['P1']}`, `P2={sev_counts['P2']}`, `P3={sev_counts['P3']}`",
            "",
            "## Suite Summary",
            "",
            "| Suite | Passed | Total | Status |",
            "|-------|--------|-------|--------|",
        ]
        def suite_sort_key(item: tuple[str, Any]) -> tuple[int, str]:
            k = item[0]
            return (int(k[1:]) if k.startswith("R") and k[1:].isdigit() else 999, k)

        for sname, sdata in sorted(self.suite_results.items(), key=suite_sort_key):
            st = "PASS" if sdata["passed"] == sdata["total"] else "FINDINGS"
            lines.append(f"| `{sname}` | {sdata['passed']} | {sdata['total']} | **{st}** |")

        lines.extend(["", "## Ranked Friction Findings", ""])
        if not self.frictions:
            lines.append("None — zero friction items recorded.")
        else:
            lines.extend(
                [
                    "| ID | Severity | Suite | Level | Personality | Title | Detail |",
                    "|----|----------|-------|-------|-------------|-------|--------|",
                ]
            )
            order = {"P0": 0, "P1": 1, "P2": 2, "P3": 3}
            for f in sorted(self.frictions, key=lambda x: (order.get(x["severity"], 9), x["id"])):
                det = f["detail"].replace("\n", " ").replace("|", "\\|")
                ttl = f["title"].replace("|", "\\|")
                lines.append(
                    f"| `{f['id']}` | **{f['severity']}** | `{f['suite']}` | `{f['level']}` | `{f['personality']}` | {ttl} | {det} |"
                )

        if self.r7_benchmarks:
            lines.extend(
                [
                    "",
                    "## R7 Real-Repository Performance Profile (3-repeat median)",
                    "",
                    "| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |",
                    "|----------|-----------|----------------|-------|---------------|--------------|",
                ]
            )
            for b in self.r7_benchmarks:
                lines.append(
                    f"| `{b['workload']}` | {b['arks_median_ms']} | {b['git_median_ms']} | {b['ratio']}x | "
                    f"{b['arks_max_rss_kb'] if b['arks_max_rss_kb'] is not None else 'n/a'} | "
                    f"{b['git_max_rss_kb'] if b['git_max_rss_kb'] is not None else 'n/a'} |"
                )

        (self.out_dir / "friction-ledger.md").write_text("\n".join(lines) + "\n", encoding="utf-8")

        # 4. venue-note.txt
        venue_lines = [
            f"venue={self.venue}",
            f"authoritative={'true' if summary['authoritative'] else 'false'}",
            f"generated_at={summary['generated_at']}",
            f"platform={platform.platform()}",
            f"python={platform.python_version()}",
            f"arks_version={arks_ver}",
            f"oracle_git_version={git_ver}",
            f"repo_head={head_sha}",
            f"github_probe={'skipped' if self.skip_github_probe else 'enabled'}",
            "note=Stock git/gh are invoked exclusively by the external verification harness as independent oracles; arks crates never spawn git or gh.",
        ]
        (self.out_dir / "venue-note.txt").write_text("\n".join(venue_lines) + "\n", encoding="utf-8")
        return summary


PACK_SUITES: dict[str, list[str]] = {
    "core": ["R1", "R2", "R3", "R4", "R5", "R6", "R7"],
    "pack-a": ["R8", "R9"],
    "pack-b": ["R10", "R11"],
    "pack-c": ["R12", "R13"],
    "pack-d": ["R14", "R15"],
    "pack-e": ["R16", "R17"],
    "all": [
        "R1", "R2", "R3", "R4", "R5", "R6", "R7",
        "R8", "R9", "R10", "R11", "R12", "R13",
        "R14", "R15", "R16", "R17",
    ],
}


def main() -> int:
    parser = argparse.ArgumentParser(description="Run v1.0 arks dogfooding maintenance routine (R1-R17)")
    parser.add_argument("--arks-bin", default="target/release/arks", help="Path to compiled arks binary")
    parser.add_argument("--repo", default=".", help="Path to modootoday/arks repository root")
    parser.add_argument(
        "--out-dir",
        default=".spec.local/dogfood/latest",
        help="Output directory for telemetry.jsonl, summary.json, friction-ledger.md, venue-note.txt",
    )
    parser.add_argument(
        "--wave",
        default="baseline",
        choices=["baseline", "fix", "convergence", "routine"],
        help="Telemetry wave tag",
    )
    parser.add_argument(
        "--venue",
        default="host-advisory",
        choices=["host-advisory", "docker-cleanroom"],
        help="Execution venue label",
    )
    parser.add_argument(
        "--pack",
        default="all",
        choices=sorted(PACK_SUITES.keys()),
        help="Scenario pack selector (core=R1..R7, pack-a=R8..R9, pack-b=R10..R11, pack-c=R12..R13, pack-d=R14..R15, pack-e=R16..R17, all=R1..R17; overridden by --suites)",
    )
    parser.add_argument(
        "--suites",
        default="",
        help="Explicit comma-separated subset of suites to run (overrides --pack)",
    )
    parser.add_argument(
        "--skip-github-probe",
        action="store_true",
        help="Skip live read-only api.github.com probe (recommended inside offline Docker clean-room)",
    )
    parser.add_argument(
        "--assert-zero-p0-p1",
        action="store_true",
        help="Exit non-zero if any P0 or P1 friction item or fsck failure is recorded",
    )
    args = parser.parse_args()

    arks_bin = pathlib.Path(args.arks_bin)
    if not arks_bin.is_file():
        print(f"FAIL: arks binary not found at {arks_bin}", file=sys.stderr)
        return 2

    runner = DogfoodRunner(
        arks_bin=arks_bin,
        repo_root=pathlib.Path(args.repo),
        out_dir=pathlib.Path(args.out_dir),
        wave=args.wave,
        venue=args.venue,
        skip_github_probe=args.skip_github_probe,
    )
    suite_map = {
        "R1": runner.suite_r1,
        "R2": runner.suite_r2,
        "R3": runner.suite_r3,
        "R4": runner.suite_r4,
        "R5": runner.suite_r5,
        "R6": runner.suite_r6,
        "R7": runner.suite_r7,
        "R8": runner.suite_r8,
        "R9": runner.suite_r9,
        "R10": runner.suite_r10,
        "R11": runner.suite_r11,
        "R12": runner.suite_r12,
        "R13": runner.suite_r13,
        "R14": runner.suite_r14,
        "R15": runner.suite_r15,
        "R16": runner.suite_r16,
        "R17": runner.suite_r17,
    }
    if args.suites.strip():
        requested = [s.strip().upper() for s in args.suites.split(",") if s.strip()]
    else:
        requested = list(PACK_SUITES[args.pack])
    try:
        for s in requested:
            if s not in suite_map:
                print(f"FAIL: unknown suite {s!r}", file=sys.stderr)
                return 2
            print(f"[dogfood] running {s} ...", flush=True)
            res = suite_map[s]()
            runner.suite_results[s] = res
            print(f"[dogfood] {s}: {res['passed']}/{res['total']} passed", flush=True)
        summary = runner.write_artifacts()
    finally:
        runner.cleanup()

    fc = summary["friction_counts"]
    print(
        f"[dogfood] done ({args.venue}/{args.wave}): commands={summary['commands_recorded']} "
        f"fallbacks={summary['fallback_used_count']} fsck_failures={summary['fsck_failures']} "
        f"P0={fc['P0']} P1={fc['P1']} P2={fc['P2']} P3={fc['P3']}"
    )
    print(f"[dogfood] artifacts written to {args.out_dir}")

    if args.assert_zero_p0_p1 and (fc["P0"] > 0 or fc["P1"] > 0 or summary["fsck_failures"] > 0):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
