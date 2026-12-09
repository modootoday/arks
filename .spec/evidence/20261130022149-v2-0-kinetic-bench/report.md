# arks v2.0 Kinetic Reliability, Stability & Performance Report (`arks-kinetic-bench/v1`)

- **Generated (UTC):** `2026-11-30T02:21:49Z`
- **arks binary:** `arks version 1.3.0`
- **Stock Git oracle:** `git version 2.43.0`
- **Venue:** `in_docker=True`, `cpus=2`, `cgroup_mem=805306368`
- **Suites passed:** **6 / 6**
- **Overall verdict:** **PASS**
- **Peak child RSS (benchmark process tree):** `24684 kB`

## Suite Summary

| Suite | Capability | Key Throughput / Latency | Integrity & Stability | Verdict |
|---|---|---|---|---|
| **K1** | K-Flow (`draft`/`sl`/`revset`/`absorb`/`amend`/`undo`/`redo`) | `sl` p50=5.76ms, `draft` p50=54.12ms, `undo` p50=17.53ms | `git fsck`=OK, `.jjconflict`=0 | **PASS** |
| **K2** | Algebraic K-Merge Non-Blocking Conflicts | conflict integrate=37.71ms, undo=16.15ms | `git fsck` during conflict=OK, tickets=1 | **PASS** |
| **K3** | K-Scale 100-Agent Tier 1A Workspaces | 45.37 spawn/s (`p50=21.37ms`, `p95=25.61ms`) | cross-contamination=0, `.tmp`=0 | **PASS** |
| **K4** | K-Forge 32-Agent Concurrent `push --onto` | **32/32** (0 rejects), 19.16 commits/s, p50=740.13ms | `fd_delta=0`, `rss_peak=17436 kB`, `git fsck`=OK | **PASS** |
| **K5** | Zero-Node Kinetic UI 256-Req Keep-Alive Soak | p50=0.51ms, p95=1.23ms, p99=1.84ms | HTTP 200=256/256, CSP=96/96, `fd_delta=0` | **PASS** |
| **K6** | K-Agent 24-Agent Autonomous Swarm (12+12) | **24/24** converged in 1282.32ms (cloud 12/12 201, `swarm integrate`=30.76ms) | `fd_delta=0`, `.tmp`=0, `git fsck`=OK | **PASS** |

## K1 — K-Flow Per-Operation Latencies (ms)

| Operation | Count | Min | p50 | p95 | Max |
|---|---:|---:|---:|---:|---:|
| `draft` | 5 | 52.38 | 54.12 | 84.02 | 91.03 |
| `sl_smartlog` | 5 | 5.56 | 5.76 | 6.08 | 6.08 |
| `revset_query` | 5 | 4.47 | 4.64 | 4.79 | 4.8 |
| `absorb` | 3 | 75.84 | 77.24 | 78.13 | 78.22 |
| `amend` | 3 | 47.35 | 48.81 | 90.29 | 94.89 |
| `undo` | 5 | 16.77 | 17.53 | 17.68 | 17.69 |
| `redo` | 5 | 15.75 | 17.72 | 18.23 | 18.33 |
