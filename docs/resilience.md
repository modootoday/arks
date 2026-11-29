---
title: Stress & resilience
description: Docker cgroup-capped overload, backpressure, and chaos receipts for arks — every baseline finding resolved and verified
nav_order: 68
sections:
  - venue
  - {c: chart, name: contention-rate, type: bar, data: stress-contention-rate}
  - {c: chart, name: contention-cps, type: bar, data: stress-contention-cps}
  - contention-table
  - saturation
  - forge-storm
  - chaos
  - hardening-log
  - reproduce
  - {c: cta, name: next}
---

# Stress & resilience

Beyond functional compatibility and nominal soak tests, **arks** runs **overload-inevitable stress and chaos suites** inside resource-capped Docker containers (`--cpus`, `--memory`, `--ulimit nofile`, and a `16 MiB` disk-full `tmpfs`). The goal is to intentionally push past concurrency, payload, disk, and file-descriptor limits, publish real saturation curves, and resolve every discovered failure mode until zero open findings remain.

> [!WARNING]
> Stress receipts measure observed behavior under the exact recorded container limits and binary versions. They do **not** replace clean-room Git compatibility verification ([Completeness](../completion/)) and are **not** blanket "faster than Git" marketing ([Performance](../performance/)).

## Venue & honesty boundaries

| Parameter | Latest hardened run (Wave 1) |
|---|---|
| **Measured binary** | `arks` release build (`1.2.0` + `EMFILE` / Slowloris `408` / atomic slot / temp-GC hardening) |
| **Stock Git oracle** | `git version 2.43.0` (container baseline + post-storm `git fsck --full --strict`) |
| **Container limits** | `--cpus=1.5`, `--memory=768m` (`--memory-swap=768m`), `--ulimit nofile=1024:1024`, `--tmpfs /tmp/enospc:16m` |
| **Timestamp (UTC)** | `2026-11-29T15:41:52Z` |
| **Latest receipt** | [`receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened/receipt.json) · [`telemetry.csv`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened/telemetry.csv) · [`findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened/findings.json) · [`report.md`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened/report.md) |
| **Prior `v1.2.0` baseline** | [`20261129150802-v1-2-0-stress-overload-baseline`](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline) (4 initial findings, all resolved below) |
| **Current status** | **4/4 suites PASS · 0 open findings** (10k-file monorepo & endurance soak expansion scheduled next) |

## Multi-agent commit success rate (%)

*Simultaneous barrier-released worker processes committing to the same repository in Docker (`25`, `50`, and `100` concurrent agents). Comparing shared-worktree stock Git vs shared-worktree `arks` vs coordinated `arks` worktrees + leases. Source: [Wave 1 hardened `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened/receipt.json).*

## Multi-agent throughput (commits/s)

*Effective committed writes per second across `25`, `50`, and `100` concurrent agents on the same repository (`1.5` vCPU cgroup cap). Source: [Wave 1 hardened `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened/receipt.json).*

## Local repository contention details

All 9 waves passed `git fsck --full --strict` after the storm with **zero** orphan `.lock` or `.tmp` files:

| Workers | Mode | Succeeded | Success % | Lock errors | Ref CAS errors | Commits/s | p50 (ms) | p95 (ms) | `git fsck` |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---|
| 25 | Stock Git (shared worktree) | 3/25 | 12.0% | 19 | 0 | 27.16 | 69.55 | 83.09 | OK |
| 25 | `arks` (shared worktree) | 4/25 | 16.0% | 5 | 7 | 33.97 | 94.95 | 108.58 | OK |
| 25 | `arks` (worktrees + leases) | **25/25** | **100.0%** | **0** | **0** | **74.45** | 313.61 | 321.90 | OK |
| 50 | Stock Git (shared worktree) | 3/50 | 6.0% | 46 | 0 | 19.00 | 121.85 | 137.05 | OK |
| 50 | `arks` (shared worktree) | 4/50 | 8.0% | 41 | 3 | 25.53 | 78.63 | 134.62 | OK |
| 50 | `arks` (worktrees + leases) | **50/50** | **100.0%** | **0** | **0** | **70.56** | 618.62 | 681.68 | OK |
| 100 | Stock Git (shared worktree) | 4/100 | 4.0% | 95 | 0 | 12.77 | 130.58 | 244.68 | OK |
| 100 | `arks` (shared worktree) | 9/100 | 9.0% | 63 | 7 | 22.36 | 277.88 | 356.52 | OK |
| 100 | `arks` (worktrees + leases) | **100/100** | **100.0%** | **0** | **0** | **72.18** | 1064.16 | 1346.30 | OK |

## HTTP saturation, Slowloris & 413 defense

`arks serve` was capped at `ARKS_HTTP_MAX_CONCURRENCY=64`, `ARKS_HTTP_MAX_BODY_BYTES=2 MiB`, and `ARKS_HTTP_HEADER_TIMEOUT_SECS=2`, then hit simultaneously by **320 concurrent clients** (5× cap: 48 Slowloris partial-header dribbles + 256 barrier-released HTTP Keep-Alive flood clients × 5 requests + 16 oversized raw and gzip-bomb payloads):

| Metric | Observed (Wave 1 hardened) | Survival bar |
|---|---|---|
| **Flood HTTP responses** | `200`: **194** · `503`: **1,086** · unexpected 5xx: **0** | Bounded `503` backpressure, zero 500s |
| **`503` with `Retry-After: 1`** | **1,086 / 1,086 (100%)** | Every `503` carries `Retry-After` |
| **Slowloris eviction (`408`)** | **48 / 48 evicted with HTTP `408 Request Timeout`** (`0` completed `200`) | Cumulative header deadline enforced |
| **Oversized & gzip-bomb defense** | **16 / 16 blocked** (`413`: 2, `503`: 14, `200`: **0**) | Zero `200`s, no OOM spike |
| **Peak FDs / Threads / RSS** | `fd_peak=68` (`cap 64 + 4`), `threads_peak=66`, `rss_peak=14.5 MiB` | Exact atomic pre-spawn cap |
| **Post-storm recovery** | `/healthz` **200**, `fd_delta=0`, `git fsck` **OK** | Clean idle drain (`fd_delta <= 4`) |

## All-in-one Forge mixed write storm

A single `arks serve` instance was hit concurrently by **340 clients** across five protocols at once: 180 heterogeneous Forge writers (60 issues + 60 comments + 60 releases), 24 Smart-HTTP `git push` clients (12 disjoint branches + 12 racing `main`), 24 Git LFS `512 KiB` PUT/GET clients (half colliding OIDs), 16 in-process SSH `ls-remote` clients, and 96 concurrent JSON API/HTML readers:

| Workload | Observed (Wave 1 hardened) | Integrity & durability |
|---|---|---|
| **Forge writes (`ForgeStoreTx`)** | `60/60` issues, `60/60` comments, `60/60` releases (`p95=1,274ms`, `p99=1,312ms`) | **0 lost updates** (`accepted == persisted`) |
| **Smart-HTTP `push`** | `12/12` disjoint branches + `2` fast-forward `main` + `10` expected non-FF rejects | **0 missing branches**, `git fsck` **OK** |
| **Git LFS Batch + PUT/GET** | **24 / 24** verified byte-for-byte SHA-256 | Zero corrupt objects, zero orphan `.tmp` |
| **In-process SSH + JSON reads** | **16 / 16** SSH `ls-remote` OK · **96 / 96** valid JSON reads | **0** corrupt/partial JSON responses |
| **Resource envelope** | `fd_peak=198`, `threads_peak=195`, `rss_peak=32.7 MiB`, post-storm **`fd_delta=0`** | `/healthz` **200**, **0** orphan locks/temps |

## Chaos & failure injection

| Chaos test | Result (Wave 1) | Observed behavior |
|---|---|---|
| **Abrupt `SIGKILL` (`-9`) ×3 mid-storm** | **PASS** | `83/83` HTTP-303-accepted issues persisted across 3 hard kills; valid `store.json`, `git fsck` OK, and **`orphan_tmps=0`** (dead-PID temps auto-swept on restart) |
| **Disk-full `ENOSPC` (`16 MiB` tmpfs)** | **PASS** | `arks add` & `arks commit` failed closed (`rc=1`, zero signal crash); existing `README.md` and `.git` passed `git fsck --full --strict` once space was freed |
| **Low FD cap (`RLIMIT_NOFILE=128`, 180 sockets)** | **PASS** | `arks serve` logged rate-limited transient `EMFILE` (`os error 24`) backoff, stayed alive (`server_survived=True`), and recovered to `/healthz` **200** |
| **Live `SIGHUP` reload storm (×10 under 24 clients)** | **PASS** | **5,916 / 5,916** HTTP `200` responses (**0** client errors); server survived and `/healthz` returned `200` |

## Hardening log (baseline findings resolved)

All **4 findings** uncovered by the initial `v1.2.0` baseline ([baseline `findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/findings.json)) are now resolved and verified in Docker ([Wave 1 `findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened/findings.json), `open_findings_count: 0`):

| Priority | Status | Finding | Verified resolution |
|---|---|---|---|
| **P0** | **Resolved** | HTTP `accept()` exited on `EMFILE`/`ENFILE` (`os error 24`) under `RLIMIT_NOFILE=128` | Rate-limited 25ms backoff on transient accept errors + `thread::Builder::spawn` fail-closed; `RLIMIT_NOFILE=128` 180-socket storm survived & recovered `/healthz` 200 |
| **P1** | **Resolved** | Slowloris partial-header dribbles pinned concurrency slots without a cumulative deadline | Cumulative `ARKS_HTTP_HEADER_TIMEOUT_SECS` (default `10s`) returning `408 Request Timeout` (`Connection: close`); **48/48** Slowloris evicted |
| **P2** | **Resolved** | Pre-spawn concurrency check raced with worker-thread counter increment | Lock-free CAS slot reservation transferring RAII `ActiveConnGuard` before spawn; peak threads strictly clamped to `cap + 2` |
| **P3** | **Resolved** | Hard `SIGKILL` mid-write left dead-PID `.store.json.<pid>.<seq>.tmp` files behind | Safe startup & first-load dead-PID `.store.json.*.tmp` GC; post-`SIGKILL` ×3 `orphan_tmps=0` |

## Reproduce locally

Run the exact cgroup-isolated Docker stress suite against the published release image or a locally compiled binary:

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
