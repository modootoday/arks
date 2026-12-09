#!/usr/bin/env python3
"""Regression tests for scripts/install.sh target & glibc floor selection (#768)."""

from __future__ import annotations

import functools
import http.server
import json
import os
import pathlib
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
INSTALL_SH = REPO_ROOT / "scripts" / "install.sh"


def resolve_bash() -> str:
    env_bash = os.environ.get("ARKS_TEST_BASH", "").strip()
    if env_bash:
        return env_bash
    which_bash = shutil.which("bash") or "bash"
    if os.name == "nt" and which_bash.lower().endswith("\\system32\\bash.exe"):
        which_git = shutil.which("git")
        if which_git:
            git_bash = pathlib.Path(which_git).resolve().parents[1] / "bin" / "bash.exe"
            if git_bash.is_file():
                return str(git_bash)
    return which_bash


BASH_BIN = resolve_bash()


def run_install_sh(env_overrides: dict[str, str]) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    # Never inherit ambient glibc overrides from caller unless requested.
    for key in [
        "ARKS_LIBC",
        "ARKS_MIN_GLIBC",
        "ARKS_HOST_GLIBC",
        "ARKS_MANIFEST_URL",
        "ARKS_OS",
        "ARKS_ARCH",
    ]:
        env.pop(key, None)
    env["ARKS_PRINT_TRIPLE"] = "1"
    env.update(env_overrides)
    return subprocess.run(
        [BASH_BIN, str(INSTALL_SH)],
        cwd=str(REPO_ROOT),
        env=env,
        text=True,
        capture_output=True,
        check=False,
    )


def main() -> int:
    with tempfile.TemporaryDirectory() as tmpdir:
        tmp_path = pathlib.Path(tmpdir)
        manifest_path = tmp_path / "manifest.json"
        manifest_path.write_text(
            json.dumps({"schema": 1, "min_glibc": "2.39"}) + "\n", encoding="utf-8"
        )

        handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=tmpdir)
        with socketserver.TCPServer(("127.0.0.1", 0), handler) as httpd:
            port = httpd.server_address[1]
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            manifest_url = f"http://127.0.0.1:{port}/manifest.json"

            cases = [
                # Older glibc hosts MUST select static musl build + emit stderr note
                (
                    "ubuntu-22.04-x86_64",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "x86_64", "ARKS_HOST_GLIBC": "2.35", "ARKS_MANIFEST_URL": manifest_url},
                    "x86_64-unknown-linux-musl",
                    "selecting static musl build",
                ),
                (
                    "ubuntu-22.04-aarch64",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "aarch64", "ARKS_HOST_GLIBC": "2.35", "ARKS_MANIFEST_URL": manifest_url},
                    "aarch64-unknown-linux-musl",
                    "selecting static musl build",
                ),
                (
                    "debian-12-x86_64",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "amd64", "ARKS_HOST_GLIBC": "2.36", "ARKS_MANIFEST_URL": manifest_url},
                    "x86_64-unknown-linux-musl",
                    "2.36 < 2.39",
                ),
                (
                    "rhel-9-arm64",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "arm64", "ARKS_HOST_GLIBC": "2.34", "ARKS_MANIFEST_URL": manifest_url},
                    "aarch64-unknown-linux-musl",
                    "2.34 < 2.39",
                ),
                # Modern glibc >= 2.39 MUST keep gnu build with no fallback warning
                (
                    "ubuntu-24.04-x86_64",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "x86_64", "ARKS_HOST_GLIBC": "2.39", "ARKS_MANIFEST_URL": manifest_url},
                    "x86_64-unknown-linux-gnu",
                    None,
                ),
                (
                    "glibc-2.40-aarch64",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "aarch64", "ARKS_HOST_GLIBC": "2.40", "ARKS_MANIFEST_URL": manifest_url},
                    "aarch64-unknown-linux-gnu",
                    None,
                ),
                # Unknown glibc fails safe to static musl
                (
                    "unknown-glibc-x86_64",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "x86_64", "ARKS_HOST_GLIBC": "", "ARKS_MANIFEST_URL": manifest_url},
                    "x86_64-unknown-linux-musl",
                    "could not determine host glibc version",
                ),
                # Explicit overrides always win
                (
                    "override-gnu-on-old-host",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "x86_64", "ARKS_HOST_GLIBC": "2.35", "ARKS_LIBC": "gnu", "ARKS_MANIFEST_URL": manifest_url},
                    "x86_64-unknown-linux-gnu",
                    None,
                ),
                (
                    "override-musl-on-modern-host",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "x86_64", "ARKS_HOST_GLIBC": "2.40", "ARKS_LIBC": "musl", "ARKS_MANIFEST_URL": manifest_url},
                    "x86_64-unknown-linux-musl",
                    None,
                ),
                (
                    "override-min-glibc",
                    {"ARKS_OS": "Linux", "ARKS_ARCH": "x86_64", "ARKS_HOST_GLIBC": "2.35", "ARKS_MIN_GLIBC": "2.35"},
                    "x86_64-unknown-linux-gnu",
                    None,
                ),
                # macOS targets unaffected
                (
                    "darwin-arm64",
                    {"ARKS_OS": "Darwin", "ARKS_ARCH": "arm64"},
                    "aarch64-apple-darwin",
                    None,
                ),
                (
                    "darwin-x86_64",
                    {"ARKS_OS": "Darwin", "ARKS_ARCH": "x86_64"},
                    "x86_64-apple-darwin",
                    None,
                ),
            ]

            for label, env_over, expected_triple, expected_stderr in cases:
                proc = run_install_sh(env_over)
                assert proc.returncode == 0, f"{label} failed ({proc.returncode}): {proc.stderr}"
                got = proc.stdout.strip()
                assert got == expected_triple, f"{label}: expected {expected_triple}, got {got}"
                if expected_stderr is not None:
                    assert expected_stderr in proc.stderr, (
                        f"{label}: expected stderr containing {expected_stderr!r}, got {proc.stderr!r}"
                    )
                else:
                    assert proc.stderr.strip() == "", f"{label}: unexpected stderr: {proc.stderr!r}"

            # Verify raised manifest.json min_glibc (2.40) moves 2.39 host to musl
            manifest_path.write_text(
                json.dumps({"schema": 1, "min_glibc": "2.40"}) + "\n", encoding="utf-8"
            )
            proc = run_install_sh(
                {"ARKS_OS": "Linux", "ARKS_ARCH": "x86_64", "ARKS_HOST_GLIBC": "2.39", "ARKS_MANIFEST_URL": manifest_url}
            )
            assert proc.returncode == 0, proc.stderr
            assert proc.stdout.strip() == "x86_64-unknown-linux-musl"
            assert "2.39 < 2.40" in proc.stderr

            httpd.shutdown()

    print("PASS: scripts/install.sh glibc floor & triple matrix (13 cases)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
