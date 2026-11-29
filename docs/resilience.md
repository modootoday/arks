---
title: Stress & resilience
description: Docker cgroup-capped overload, backpressure, and chaos receipts for arks — including open hardening findings tracked to zero
nav_order: 68
sections:
  - venue
  - {c: chart, name: contention-rate, type: bar, data: stress-contention-rate}
  - {c: chart, name: contention-cps, type: bar, data: stress-contention-cps}
  - contention-table
  - saturation
  - forge-storm
  - chaos
  - open-findings
  - reproduce
  - {c: cta, name: next}
---

# Stress & resilience

Beyond functional compatibility and nominal soak tests, **arks** runs **overload-inevitable stress and chaos suites** inside resource-capped Docker containers (`--cpus`, `--memory`, `--ulimit nofile`, and a `16 MiB` disk-full `tmpfs`). The goal is to intentionally push past concurrency, payload, disk, and file-descriptor limits, publish the real saturation curves, and track every discovered failure mode honestly until zero open findings remain.

> [!WARNING]
> Stress receipts measure observed behavior under the exact recorded container limits and binary versions. They do **not** replace clean-room Git compatibility verification ([Completeness](../completion/)) and are **not** blanket "faster than Git" marketing ([Performance](../performance/)). Open findings discovered under chaos injection are published below alongside passing results.

## Venue & honesty boundaries

| Parameter | Baseline run (`v1.2.0`) |
|---|---|
| **Measured binary** | `arks version 1.2.0` (`ghcr.io/modootoday/arks:1.2.0`) |
| **Stock Git oracle** | `git version 2.43.0` (container baseline + post-storm `git fsck --full --strict`) |
| **Container limits** | `--cpus=1.5`, `--memory=768m` (`--memory-swap=768m`), `--ulimit nofile=1024:1024`, `--tmpfs /tmp/enospc:16m` |
| **Timestamp (UTC)** | `2026-11-29T15:08:02Z` |
| **Curated receipt** | [`receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/receipt.json) · [`telemetry.csv`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/telemetry.csv) · [`findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/findings.json) · [`report.md`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/report.md) |
| **Baseline status** | **3/4 suites PASS · 4 open hardening findings** (including 1 low-FD `EMFILE` server exit under `RLIMIT_NOFILE=128`, tracked below) |

## Multi-agent commit success rate (%)

*Simultaneous barrier-released worker processes committing to the same repository in Docker (`25`, `50`, and `100` concurrent agents). Comparing shared-worktree stock Git vs shared-worktree `arks` vs coordinated `arks` worktrees + leases. Source: [baseline `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/receipt.json).*

## Multi-agent throughput (commits/s)

*Effective committed writes per second across `25`, `50`, and `100` concurrent agents on the same repository (`1.5` vCPU cgroup cap). Source: [baseline `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/receipt.json).*

## Local repository contention details

All 9 waves passed `git fsck --full --strict` after the storm with **zero** orphan `.lock` or `.tmp` files:

| Workers | Mode | Succeeded | Success % | Lock errors | Ref CAS errors | Commits/s | p50 (ms) | p95 (ms) | `git fsck` |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---|
| 25 | Stock Git (shared worktree) | 2/25 | 8.0% | 22 | 0 | 21.91 | 57.96 | 72.00 | OK |
| 25 | `arks` (shared worktree) | 4/25 | 16.0% | 13 | 3 | 38.37 | 86.01 | 90.22 | OK |
| 25 | `arks` (worktrees + leases) | **25/25** | **100.0%** | **0** | **0** | **72.60** | 288.01 | 335.16 | OK |
| 50 | Stock Git (shared worktree) | 3/50 | 6.0% | 45 | 0 | 20.73 | 75.52 | 111.75 | OK |
| 50 | `arks` (shared worktree) | 9/50 | 18.0% | 32 | 2 | 50.12 | 126.41 | 159.44 | OK |
| 50 | `arks` (worktrees + leases) | **50/50** | **100.0%** | **0** | **0** | **74.27** | 612.06 | 651.97 | OK |
| 100 | Stock Git (shared worktree) | 7/100 | 7.0% | 91 | 0 | 18.09 | 181.88 | 295.63 | OK |
| 100 | `arks` (shared worktree) | 14/100 | 14.0% | 61 | 7 | 33.51 | 183.26 | 329.84 | OK |
| 100 | `arks` (worktrees + leases) | **100/100** | **100.0%** | **0** | **0** | **69.77** | 1261.52 | 1385.02 | OK |

## HTTP saturation, Slowloris & 413 defense

`arks serve` was capped at `ARKS_HTTP_MAX_CONCURRENCY=64` and `ARKS_HTTP_MAX_BODY_BYTES=2 MiB`, then hit simultaneously by **320 concurrent clients** (5× cap: 48 Slowloris partial-header dribbles pinning 75% of slots + 256 barrier-released HTTP Keep-Alive flood clients × 5 requests + 16 oversized raw and gzip-bomb payloads):

| Metric | Observed (`v1.2.0`) | Survival bar |
|---|---|---|
| **Flood HTTP responses** | `200`: **228** · `503`: **1,052** · unexpected 5xx: **0** | Bounded `503` backpressure, zero 500s |
| **`503` with `Retry-After: 1`** | **1,052 / 1,052 (100%)** | Every `503` carries `Retry-After` |
| **Oversized & gzip-bomb defense** | **16 / 16 blocked** (`413`: 4, `503`: 12, `200`: **0**) | Zero `200`s, no OOM spike |
| **Peak FDs / Threads / RSS** | `fd_peak=68` (`cap 64 + 4`), `threads_peak=66`, `rss_peak=10.7 MiB` | Strict resource ceiling |
| **Post-storm recovery** | `/healthz` **200**, `fd_delta=0`, `git fsck` **OK** | Clean idle drain (`fd_delta <= 4`) |
| **Hardening observation** | 48 Slowloris sockets completed `200` after holding slots for 2s+ | Tracked as open finding (cumulative header deadline needed) |

## All-in-one Forge mixed write storm

A single `arks serve` instance was hit concurrently by **340 clients** across five protocols at once: 180 heterogeneous Forge writers (60 issues + 60 comments + 60 releases), 24 Smart-HTTP `git push` clients (12 disjoint branches + 12 racing `main`), 24 Git LFS `512 KiB` PUT/GET clients (half colliding OIDs), 16 in-process SSH `ls-remote` clients, and 96 concurrent JSON API/HTML readers:

| Workload | Observed (`v1.2.0`) | Integrity & durability |
|---|---|---|
| **Forge writes (`ForgeStoreTx`)** | `60/60` issues, `60/60` comments, `60/60` releases (`p95=1,585ms`, `p99=1,599ms`) | **0 lost updates** (`accepted == persisted`) |
| **Smart-HTTP `push`** | `12/12` disjoint branches + `2` fast-forward `main` + `10` expected non-FF rejects | **0 missing branches**, `git fsck` **OK** |
| **Git LFS Batch + PUT/GET** | **24 / 24** verified byte-for-byte SHA-256 | Zero corrupt objects, zero orphan `.tmp` |
| **In-process SSH + JSON reads** | **16 / 16** SSH `ls-remote` OK · **96 / 96** valid JSON reads | **0** corrupt/partial JSON responses |
| **Resource envelope** | `fd_peak=215`, `threads_peak=213`, `rss_peak=30.3 MiB`, post-storm **`fd_delta=0`** | `/healthz` **200**, **0** orphan locks/temps |

## Chaos & failure injection

| Chaos test | Result (`v1.2.0`) | Observed behavior |
|---|---|---|
| **Abrupt `SIGKILL` (`-9`) ×3 mid-storm** | **PASS** | `79/79` HTTP-303-accepted issues persisted across 3 hard kills; valid `store.json` & `git fsck` OK (3 dead-PID `.store.json.*.tmp` files left uncollected; tracked for startup GC) |
| **Disk-full `ENOSPC` (`16 MiB` tmpfs)** | **PASS** | `arks add` & `arks commit` failed closed (`rc=1`, zero signal crash); existing `README.md` and `.git` passed `git fsck --full --strict` once space was freed |
| **Low FD cap (`RLIMIT_NOFILE=128`, 180 sockets)** | **FAIL (open bug)** | `arks serve` exited with `rc=1` (`error: io: Too many open files (os error 24)`) when `listener.accept()` returned `EMFILE`. Tracked as **P0** below. |
| **Live `SIGHUP` reload storm (×10 under 24 clients)** | **PASS** | **5,642 / 5,642** HTTP `200` responses (**0** client errors); server survived and `/healthz` returned `200` |

## Open hardening findings (tracked to zero)

The baseline `v1.2.0` stress run uncovered **4 concrete hardening items** (0 silent data corruption; 1 low-FD process exit; 3 DoS/burst/hygiene items). All four are tracked in [`findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/findings.json) and driven iteratively to zero under our hardening plan:

| Priority | Status | Finding | Operator workaround until patched |
|---|---|---|---|
| **P0** | Open | HTTP `accept()` exits the server on `EMFILE`/`ENFILE` (`os error 24`) under very low `RLIMIT_NOFILE=128` | Keep `LimitNOFILE=65536` (already set in `deploy/systemd/arks-serve.service`) and keep `ARKS_HTTP_MAX_CONCURRENCY` below process FD limits |
| **P1** | Open | Slowloris partial-header dribbles reset the per-`read()` 30s timeout and can hold concurrency slots without a cumulative header deadline | Place `arks serve` behind Caddy or nginx (`deploy/Caddyfile`, `deploy/nginx.conf`) on public networks |
| **P2** | Open | Concurrency cap check runs before thread spawn while active counter increments inside the worker thread | No operator action needed; atomic pre-spawn reservation eliminates excess burst spawns |
| **P3** | Open | Hard `SIGKILL` mid-write leaves dead-PID `.store.json.<pid>.<seq>.tmp` files behind (canonical `store.json` stays intact) | Safe to ignore or prune stale `.tmp` files; automatic startup GC planned |

## Reproduce locally

Run the exact cgroup-isolated Docker stress suite against the published `v1.2.0` image or your own local release build:

```bash
# Against released ghcr.io/modootoday/arks:1.2.0:
bash verify/stress/run-stress-docker.sh --profile overload

# Against a locally compiled binary:
cargo build -p arks --release
bash verify/stress/run-stress-docker.sh --profile overload --arks-bin target/release/arks
```

Receipts, telemetry CSVs, and Markdown summaries are written to `verify/out/stress-overload/`. Maintainers promote verified Docker receipts to `.spec/evidence/` and refresh these charts via `python3 verify/stress/promote-receipt.py`.

## Next

[Performance](../performance/) [Concurrent sessions](../concurrent-sessions/) [Operations & deploy](../operations/) [Completeness](../completion/) [Limits](../limits/)
