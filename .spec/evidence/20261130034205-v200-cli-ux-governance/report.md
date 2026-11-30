# arks v2.0 CLI UX, Adaptive CommandFactory & Governance Clean-Room Report

- **Generated (UTC):** `2026-11-30T03:42:05Z`
- **Branch scope:** `v2.0` (isolated from frozen `main` / `v1.0`)
- **arks binary:** `arks version 1.3.0` (`target/release/arks`, plus `--features vfs` verified)
- **Overall verdict:** **PASS** (`in_docker: true`)

## 1. Clean-Room Verification Venue A — `arks-verify-m1:0.1.0` (`git version 2.39.5`)

Executed with `--cpus=2 --memory=768m` against `/usr/local/bin/arks` and stock `/usr/bin/git` (`2.39.5`):

| Check | Result | Key Metrics |
|---|---|---|
| **G40 Clean-Room IP & License** | **PASS** | `packages=161`, `ws_members=21`, `rs_scanned=439`, `violations=0` |
| **U1 Help Hierarchy & Nested `--help`** | **PASS** | `65/65` Kinetic + nested subcommand help cases verified; `0` bogus `git-<cmd>(1)` fallbacks |
| **U1+U3 `arks help --json` Introspection** | **PASS** | `arks-cli-help/v1` live from `CommandRegistry` (`127` commands under `arks`, `>=6` layers, `>=5` flag extensions); `0` Kinetic leaks under `git`/`gh` |
| **U2+U3 Umbrella, `workspace`/`ws`, Unified `lease` & `--json`** | **PASS** | `arks kinetic <verb>` transparent forwarding across all verbs; `workspace` == `ws` == `arks kinetic workspace`; unified `arks lease` (v1 resource + v2 intent JSON array) + `git` v1 preservation |
| **U4 OD-1 Read-Only Safety** | **PASS** | `0` `.git/arks/v2/` sidecar creations across `kinetic status`, `sl`, `revset`, `conflict list/inspect`, `op log`, `doctor` on classic repos |
| **U4 Ergonomics (`completion`, typos, `shim remove`, `doctor`)** | **PASS** | 4 shells generated live from `CommandRegistry`; typo suggestions personality-scoped; `shim remove` works; `doctor --json` reports Kinetic state |
| **U5 Zero Leaked Internal Governance Tokens** | **PASS** | `0` leaked tokens across CLI `--help`, stdout, stderr (`hub`, `agent`, `serve`, `daemon`, `kinetic`, `lease`, `gitk`, `scalar`) |
| **U6 Strict Personality Isolation & `git fsck`** | **PASS** | All Kinetic verbs rejected under `ARKS_PERSONALITY=git|gh`; stock `git fsck --full --strict` = `0` errors |

## 2. Clean-Room Verification Venue B — `arks-stress:latest` (`git version 2.43.0`, cgroup `--cpus=2 --memory=768m`)

Re-ran `verify/bench/run-kinetic-bench-docker.sh` (`arks-kinetic-bench/v1`) after the Adaptive `CommandFactory` + `CommandRegistry` core rewrite:

| Suite | Capability | Measured Result | Verdict |
|---|---|---|---|
| **K1** | K-Flow latencies | `sl` p50 `5.95ms`, `revset` p50 `5.01ms`, `undo` p50 `18.13ms`, `redo` p50 `18.68ms`, `git fsck` OK | **PASS** |
| **K2** | Non-blocking conflicts | conflict integrate `39.91ms`, `undo` `17.49ms`, `git fsck` OK | **PASS** |
| **K3** | 100-agent Tier 1A workspaces | `44.38 spawn/s` (`p50=22.18ms`, `p95=25.13ms`), `0` cross-contamination, `0` `.tmp` | **PASS** |
| **K4** | 32-agent concurrent `push --onto` | `32/32` (`0` rejects), `19.24 commits/s`, `fd_delta=0`, `git fsck` OK | **PASS** |
| **K5** | Zero-Node Kinetic UI 256-req soak | `p50=0.51ms`, `p95=1.18ms`, `p99=1.96ms`, `256/256` 200, `96/96` CSP, `fd_delta=0` | **PASS** |
| **K6** | 24-agent autonomous swarm (12+12) | `24/24` converged in `1312.55ms` (`12/12` cloud 201), `fd_delta=0`, `git fsck` OK | **PASS** |
