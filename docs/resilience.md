---
title: Stress & resilience
description: Docker cgroup-capped overload, 10k-file monorepo, endurance soak, and chaos receipts for arks
nav_order: 68
sections:
  - venue
  - {c: chart, name: contention-rate, type: bar, data: stress-contention-rate}
  - {c: chart, name: contention-cps, type: bar, data: stress-contention-cps}
  - contention-table
  - saturation
  - forge-storm
  - {c: chart, name: monorepo-s4, type: bar, data: stress-monorepo-s4}
  - monorepo-table
  - chaos
  - soak
  - hardening-log
  - reproduce
  - {c: cta, name: next}
---

# Stress & resilience

Beyond functional compatibility and nominal soak tests, **arks** runs **overload-inevitable stress, monorepo, endurance soak, and chaos suites** inside resource-capped Docker containers (`--cpus`, `--memory`, `--ulimit nofile`, and a `16 MiB` disk-full `tmpfs`). The goal is to intentionally push past concurrency, payload, disk, memory, and file-descriptor limits, publish real saturation curves, and resolve every discovered failure mode until zero open findings remain.

> [!WARNING]
> Stress receipts measure observed behavior under the exact recorded container limits and binary versions. They do **not** replace clean-room Git compatibility verification ([Completeness](../completion/)) and are **not** blanket "faster than Git" marketing ([Performance](../performance/)).

## Venue & honesty boundaries

| Parameter | Latest full-suite run (Wave 2: S1–S6) |
|---|---|
| **Measured binary** | `arks` release build (`1.2.0` + Wave 1 server hardening) |
| **Stock Git oracle** | `git version 2.43.0` (container baseline + post-storm `git fsck --full --strict`) |
| **Container limits** | `--cpus=1.5`, `--memory=512m` (`--memory-swap=512m`), `--ulimit nofile=1024:1024`, `--tmpfs /tmp/enospc:16m` |
| **Timestamp (UTC)** | `2026-11-29T16:24:21Z` |
| **Latest receipt** | [`receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline/receipt.json) · [`telemetry.csv`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline/telemetry.csv) · [`findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline/findings.json) · [`report.md`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline/report.md) |
| **Prior receipts** | [`v1.2.0` baseline](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline) (4 findings) · [Wave 1 hardened](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened) (4 resolved) |
| **Current status** | **6/6 survival suites PASS · 2 open P2 findings** surfaced by new 10k-monorepo & endurance soak coverage (next hardening wave in progress) |

## Multi-agent commit success rate (%)

*Simultaneous barrier-released worker processes committing to the same repository in Docker (`25`, `50`, and `100` concurrent agents). Comparing shared-worktree stock Git vs shared-worktree `arks` vs coordinated `arks` worktrees + leases. Source: [Wave 2 `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline/receipt.json).*

## Multi-agent throughput (commits/s)

*Effective committed writes per second across `25`, `50`, and `100` concurrent agents on the same repository (`1.5` vCPU, `512 MiB` RAM cgroup cap). Source: [Wave 2 `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline/receipt.json).*

## Local repository contention details

All 9 waves passed `git fsck --full --strict` after the storm with **zero** orphan `.lock` or `.tmp` files:

| Workers | Mode | Succeeded | Success % | Lock errors | Ref CAS errors | Commits/s | p50 (ms) | p95 (ms) | `git fsck` |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---|
| 25 | Stock Git (shared worktree) | 2/25 | 8.0% | 22 | 0 | 22.44 | 63.27 | 77.51 | OK |
| 25 | `arks` (shared worktree) | 2/25 | 8.0% | 20 | 0 | 28.95 | 35.80 | 56.58 | OK |
| 25 | `arks` (worktrees + leases) | **25/25** | **100.0%** | **0** | **0** | **67.48** | 326.20 | 358.07 | OK |
| 50 | Stock Git (shared worktree) | 3/50 | 6.0% | 46 | 0 | 18.64 | 101.75 | 134.36 | OK |
| 50 | `arks` (shared worktree) | 8/50 | 16.0% | 30 | 4 | 39.61 | 110.63 | 180.86 | OK |
| 50 | `arks` (worktrees + leases) | **50/50** | **100.0%** | **0** | **0** | **73.77** | 593.51 | 656.10 | OK |
| 100 | Stock Git (shared worktree) | 6/100 | 6.0% | 92 | 0 | 16.66 | 261.69 | 322.29 | OK |
| 100 | `arks` (shared worktree) | 8/100 | 8.0% | 79 | 6 | 24.12 | 169.25 | 263.78 | OK |
| 100 | `arks` (worktrees + leases) | **100/100** | **100.0%** | **0** | **0** | **71.89** | 1177.09 | 1297.12 | OK |

## HTTP saturation, Slowloris & 413 defense

`arks serve` was capped at `ARKS_HTTP_MAX_CONCURRENCY=64`, `ARKS_HTTP_MAX_BODY_BYTES=2 MiB`, and `ARKS_HTTP_HEADER_TIMEOUT_SECS=2`, then hit simultaneously by **320 concurrent clients** (5× cap: 48 Slowloris partial-header dribbles + 256 barrier-released HTTP Keep-Alive flood clients × 5 requests + 16 oversized raw and gzip-bomb payloads):

| Metric | Observed (Wave 2) | Survival bar |
|---|---|---|
| **Flood HTTP responses** | `200`: **220** · `503`: **1,060** · unexpected 5xx: **0** | Bounded `503` backpressure, zero 500s |
| **`503` with `Retry-After: 1`** | **1,060 / 1,060 (100%)** | Every `503` carries `Retry-After` |
| **Slowloris eviction (`408`)** | **48 / 48 evicted with HTTP `408 Request Timeout`** (`0` completed `200`) | Cumulative header deadline enforced |
| **Oversized & gzip-bomb defense** | **16 / 16 blocked** (`413`: 2, `503`: 14, `200`: **0**) | Zero `200`s, no OOM spike |
| **Peak FDs / Threads / RSS** | `fd_peak=68` (`cap 64 + 4`), `threads_peak=66`, `rss_peak=14.5 MiB` | Exact atomic pre-spawn cap |
| **Post-storm recovery** | `/healthz` **200**, `fd_delta=0`, `git fsck` **OK** | Clean idle drain (`fd_delta <= 4`) |

## All-in-one Forge mixed write storm

A single `arks serve` instance was hit concurrently by **340 clients** across five protocols at once: 180 heterogeneous Forge writers (60 issues + 60 comments + 60 releases), 24 Smart-HTTP `git push` clients (12 disjoint branches + 12 racing `main`), 24 Git LFS `512 KiB` PUT/GET clients (half colliding OIDs), 16 in-process SSH `ls-remote` clients, and 96 concurrent JSON API/HTML readers:

| Workload | Observed (Wave 2) | Integrity & durability |
|---|---|---|
| **Forge writes (`ForgeStoreTx`)** | `60/60` issues, `60/60` comments, `60/60` releases (`p95=1,281ms`, `p99=1,344ms`) | **0 lost updates** (`accepted == persisted`) |
| **Smart-HTTP `push`** | `12/12` disjoint branches + `1` fast-forward `main` + `11` expected non-FF rejects | **0 missing branches**, `git fsck` **OK** |
| **Git LFS Batch + PUT/GET** | **24 / 24** verified byte-for-byte SHA-256 | Zero corrupt objects, zero orphan `.tmp` |
| **In-process SSH + JSON reads** | **16 / 16** SSH `ls-remote` OK · **96 / 96** valid JSON reads | **0** corrupt/partial JSON responses |
| **Resource envelope** | `fd_peak=212`, `threads_peak=209`, `rss_peak=29.9 MiB`, post-storm **`fd_delta=0`** | `/healthz` **200**, **0** orphan locks/temps |

## Large monorepo (10,002 files) wall-clock (ms)

*Side-by-side wall-clock comparison on an identical 10,002-file monorepo (100 packages × 100 files + 4,000-line `xdiff` fixture + `2 MiB` binary payload) under a strict `--memory=512m` Docker cgroup cap (lower is faster). Source: [Wave 2 `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline/receipt.json).*

## Large monorepo & pack/xdiff memory cap

Both `arks` and stock Git ran identically generated 10,002-file repositories under `--memory=512m` (`--memory-swap=512m`) with post-operation `git fsck --full --strict` verification on both the working repo and bare clone:

| Operation | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | Notes |
|---|---:|---:|---:|---|
| Initial `add .` (10,002 files) | 3,965.2 | **788.0** | **0.20×** | 5× faster bulk staging |
| Initial `commit` | 156.2 | **30.0** | **0.19×** | 5.2× faster tree write |
| `status --porcelain` (clean) | 32.4 | 114.5 | 3.53× | Tracked as open P2 finding (redundant `stat()` calls) |
| `status --porcelain` (50 dirty + 10 untracked) | 37.0 | 119.3 | 3.23× | Exact output parity with stock Git |
| `diff --stat` (50 dirty + 4,000-line `xdiff`) | 65.9 | 216.4 | 3.28× | Tracked as open P2 finding (zeroed Unix stat cache) |
| `diff` (full patch) | 91.4 | 238.0 | 2.61× | Non-empty unified diff |
| Incremental `add` + `commit` | 315.6 | **140.3** | **0.44×** | Combined incremental round-trip |
| `repack -ad` | 994.0 | 1,094.2 | 1.10× | Passes `git fsck --full --strict` |
| `clone --bare` | 12.9 | **5.0** | **0.39×** | Passes `git fsck --full --strict` |

- **Peak child RSS:** `63.6 MiB` (`< 512 MiB` cap), zero OOM kills, zero orphan `.lock`/`.tmp` files.

## Chaos & failure injection

| Chaos test | Result (Wave 2) | Observed behavior |
|---|---|---|
| **Abrupt `SIGKILL` (`-9`) ×3 mid-storm** | **PASS** | `80/80` HTTP-303-accepted issues persisted across 3 hard kills; valid `store.json`, `git fsck` OK, and **`orphan_tmps=0`** |
| **Disk-full `ENOSPC` (`16 MiB` tmpfs)** | **PASS** | `arks add` & `arks commit` failed closed (`rc=1`, zero signal crash); existing `README.md` and `.git` passed `git fsck --full --strict` once space was freed |
| **Low FD cap (`RLIMIT_NOFILE=128`, 180 sockets)** | **PASS** | `arks serve` logged rate-limited transient `EMFILE` (`os error 24`) backoff, stayed alive (`server_survived=True`), and recovered to `/healthz` **200** |
| **Live `SIGHUP` reload storm (×10 under 24 clients)** | **PASS** | **6,022 / 6,022** HTTP `200` responses (**0** client errors); server survived and `/healthz` returned `200` |

## Long-running endurance soak (5 min mixed load)

A single `arks serve` process ran continuously for **300.15s** under sustained heterogeneous load (8 Keep-Alive HTTP readers + 2 Forge writers + Smart-HTTP `push` + Git LFS PUT/GET + in-process SSH `ls-remote` + live `SIGHUP` reload every 30s) with 10s `/proc` telemetry sampling:

| Metric | Observed (Wave 2) | Endurance bar |
|---|---|---|
| **HTTP Keep-Alive reads** | **46,467 / 46,467** HTTP `200` (`0` 5xx, `0` corrupt JSON) | Zero unexpected errors |
| **Forge durable writes** | **1,306 / 1,306** (`653` issues + `653` comments, **`0` lost updates**) | `accepted == persisted` |
| **Push / LFS / SSH / `SIGHUP`** | `196/196` pushes · `196/196` LFS SHA-256 · `143/143` SSH · `9` live `SIGHUP`s | Zero errors across all protocols |
| **FD & thread stability** | `fd_before=5`, `fd_peak=15`, `fd_after=5` (**`fd_delta=0`**), `threads_peak=12` | No descriptor or thread leak |
| **Latency & RSS drift** | `p95`: `1.60ms` (Q1) → `4.89ms` (Q4) · `RSS`: `16.2 MiB` (Q2) → `23.6 MiB` (Q4) (`+7.4 MiB`) | Tracked as open P2 finding (per-request `ForgeStore` lock + clone) |
| **Post-soak integrity** | `/healthz` **200**, `git fsck --full --strict` **OK**, `0` orphan locks/temps | Clean shutdown & intact repo |

## Hardening log (findings & resolutions)

All **4 findings** from the initial `v1.2.0` baseline are resolved and verified. Expanding coverage to the 10,002-file monorepo and 5-minute endurance soak surfaced **2 new P2 findings** currently queued for the next hardening wave ([Wave 2 `findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline/findings.json)):

| Priority | Status | Finding | Verified resolution / next action |
|---|---|---|---|
| **P0** | **Resolved** | HTTP `accept()` exited on `EMFILE`/`ENFILE` (`os error 24`) under `RLIMIT_NOFILE=128` | Rate-limited 25ms backoff on transient accept errors + `thread::Builder::spawn` fail-closed; `RLIMIT_NOFILE=128` 180-socket storm survived & recovered `/healthz` 200 |
| **P1** | **Resolved** | Slowloris partial-header dribbles pinned concurrency slots without a cumulative deadline | Cumulative `ARKS_HTTP_HEADER_TIMEOUT_SECS` (default `10s`) returning `408 Request Timeout` (`Connection: close`); **48/48** Slowloris evicted |
| **P2** | **Resolved** | Pre-spawn concurrency check raced with worker-thread counter increment | Lock-free CAS slot reservation transferring RAII `ActiveConnGuard` before spawn; peak threads strictly clamped to `cap + 2` |
| **P3** | **Resolved** | Hard `SIGKILL` mid-write left dead-PID `.store.json.<pid>.<seq>.tmp` files behind | Safe startup & first-load dead-PID `.store.json.*.tmp` GC; post-`SIGKILL` ×3 `orphan_tmps=0` |
| **P2** | **Open** | 10k-file monorepo `status` (`3.53×`) and `diff` (`3.28×`) slower than stock Git due to zeroed Unix index stat fields (`ino`/`uid`/`gid`) and triple `stat()` syscalls | Populate Unix stat fields in `stage_blob_entry`, collapse status/untracked `stat()` calls, and add clean-entry fast path in `diff` |
| **P2** | **Open** | Unified API handler acquires exclusive `ForgeStore` write mutex and deep-clones the store on every HTTP request (including `GET` and Web UI routes), causing `3×` p95 drift and `+7.4 MiB` RSS growth under soak | Early-return non-API paths, cache `Arc<ForgeStore>` for lock-free read handlers, and stream `/api/v1/*` JSON directly |

## Reproduce locally

Run the exact cgroup-isolated Docker stress suite against the published release image or a locally compiled binary:

```bash
# Against released ghcr.io/modootoday/arks:1.2.0:
bash verify/stress/run-stress-docker.sh --profile overload --memory 512m

# Against a locally compiled binary:
cargo build -p arks --release
bash verify/stress/run-stress-docker.sh --profile overload --memory 512m --arks-bin target/release/arks
```

Receipts, telemetry CSVs, and Markdown summaries are written to `verify/out/stress-overload/`. Maintainers promote verified Docker receipts to `.spec/evidence/` and refresh these charts via `python3 verify/stress/promote-receipt.py`.

## Next

[Performance](../performance/) [Concurrent sessions](../concurrent-sessions/) [Operations & deploy](../operations/) [Completeness](../completion/) [Limits](../limits/)

