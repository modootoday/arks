#!/usr/bin/env python3
"""v1.0 Dogfooding Maintenance Routine Harness (R1-R7 / D1-D4).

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
import datetime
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
import tempfile
import time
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
        for shim_name, expect_substr in [("git", "git version"), ("gh", "gh version")]:
            shim_path = shim_dir / shim_name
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
        only_ok = r_only["ok"] and (sel_dir / "git").exists() and not (sel_dir / "gh").exists()
        if r_only["ok"] and not only_ok:
            self.record_friction(
                suite="R6",
                level="D1",
                severity="P2",
                title="shim install --only git did not isolate git symlink",
                argv=["shim", "install", "--only", "git", "--dir", "<tmp>"],
                detail=f"git_exists={(sel_dir / 'git').exists()}, gh_exists={(sel_dir / 'gh').exists()}",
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
        for sname, sdata in sorted(self.suite_results.items()):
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


def main() -> int:
    parser = argparse.ArgumentParser(description="Run v1.0 arks dogfooding maintenance routine (R1-R7)")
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
        "--suites",
        default="R1,R2,R3,R4,R5,R6,R7",
        help="Comma-separated subset of suites to run (default: R1,R2,R3,R4,R5,R6,R7)",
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
    }
    requested = [s.strip().upper() for s in args.suites.split(",") if s.strip()]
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
