# `v1.0` Full Security, CLI, Server, and Brand Convergence Receipt

- **Generated (UTC):** `2026-11-30T11:20:00Z`
- **Target branch:** `v1.0` (base `7c1ef8c`, 18 workspace crates, zero `v2.0` Kinetic infrastructure)
- **Overall verdict:** **PASS** (all 5 authoritative verification gates green)

## Gate Summary

| Pillar | Verification Gate | Authoritative Result |
|--------|-------------------|----------------------|
| **1. Boundary & Supply Chain** | 18-crate lock, 0 Kinetic files/leaks, live OSV.dev `Cargo.lock`, 18/18 `cargo package`, strict drift audit, `docs/resilience.md` untouched | **PASS** — `18` crates, `0` Kinetic files/leaks, **`0/140` OSV CVEs**, `18/18` packaged, **`0` drift errors / `0` warnings**, `docs/resilience.md` untouched |
| **2. Docker Clean-Room CLI UX** | `verify-v1-cli-ux-docker.py` inside `arks-stress:latest` (`in_docker: true`) | **PASS** — `7` v1.0 layers, `6/6` checks PASS (`arks`: 105, `git`: 67, `gh`: 42), `0` Kinetic leakage |
| **3. Docker Cgroup Stress & 5m Soak** | `S1`–`S6` overload + chaos + 300s soak (`--memory 512m`) | **PASS (`6/6`, 0 findings)** — S1 100-agent `100.0%` (`61.05 c/s`), S2 `48/48` Slowloris `408` + `fd_delta=0`, S3 180-writer Forge `0` lost updates, S4 10k monorepo `64,200 kB` RSS, S5a `SIGKILL x3` `persisted=73/73` & `orphan_locks=0` & `orphan_tmps=0`, S6 5m soak `46733` HTTP 200 & `0` lost updates & `fd_delta=0` |
| **4. Docker Cgroup 24-Workload Scale** | `run-scale-docker.sh --cpus 2 --memory 768m --repeats 5 --assert-targets` | **PASS (EXIT 0)** — **`21/24 <= 1.00x`** stock Git 2.43.0, **`0 > 1.20x`**, **`0.723x`** geomean, **`0.98x`** pack ratio (`637 KB` vs `653 KB`), peak RSS `22492 kB`, `git fsck` + `git verify-pack` PASS |
| **5. Post-SIGKILL Recovery Hardening** | Regression caught by Docker S5a and fixed in Wave 10 | **PASS** — `store.json.lock` and `arks-ref-gate.lock` now reclaim dead-PID lockfiles immediately (Linux `/proc`) and sweep dead-PID lockfiles during `arks serve` startup GC (`sweep_stale_temps`), verified by new unit tests and `S5a` `73/73` persisted with `orphan_locks=0` |

## Scope & Honesty Notes

- Pure `v1.0` GA domain preserved throughout Waves 1–10: `18` crates in `Cargo.toml`, zero `arks-kinetic` / `arks-revset` / `arks-vfs` crates, zero Kinetic CLI/REST/Web/audio assets, `docs/resilience.md` untouched.
- Verbatim structured receipts for every gate are embedded in `receipt.json` alongside this report.
