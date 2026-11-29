---
title: Stress & resilience
description: Docker cgroup-capped overload, 10k-file monorepo, endurance soak, and chaos receipts for arks — 6/6 suites PASS with zero open findings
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

Beyond functional compatibility and nominal soak tests, **arks** runs **overload-inevitable stress, 10,000-file monorepo, endurance soak, and chaos suites** inside resource-capped Docker containers (`--cpus`, `--memory`, `--ulimit nofile`, and a `16 MiB` disk-full `tmpfs`). The goal is to intentionally push past concurrency, payload, disk, memory, and file-descriptor limits, publish real saturation curves, and resolve every discovered failure mode until **zero open findings** remain.

> [!WARNING]
> Stress receipts measure observed behavior under the exact recorded container limits and binary versions. They do **not** replace clean-room Git compatibility verification ([Completeness](../completion/)) and are **not** blanket "faster than Git" marketing ([Performance](../performance/)).

## Venue & honesty boundaries

| Parameter | Final zero-findings run (all 6 suites) |
|---|---|
| **Measured binary** | `arks` release build (`1.2.0` + full overload, monorepo stat-cache, and lock-free `Arc<ForgeStore>` hardening) |
| **Stock Git oracle** | `git version 2.43.0` (container baseline + post-storm `git fsck --full --strict`) |
| **Container limits** | `--cpus=1.5`, `--memory=512m` (`--memory-swap=512m`), `--ulimit nofile=1024:1024`, `--tmpfs /tmp/enospc:16m` |
| **Timestamp (UTC)** | `2026-11-29T16:48:22Z` |
| **Latest receipt** | [`receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json) · [`telemetry.csv`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/telemetry.csv) · [`findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/findings.json) · [`report.md`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/report.md) |
| **Convergence history** | [`v1.2.0` baseline](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline) (4 open) → [Wave 1](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened) (4 resolved) → [Wave 2](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline) (2 new P2) → **Final (0 open)** |
| **Current status** | **6/6 suites PASS · 0 open findings (`P0=0, P1=0, P2=0, P3=0`)** |

## Multi-agent commit success rate (%)

*Simultaneous barrier-released worker processes committing to the same repository in Docker (`25`, `50`, and `100` concurrent agents). Comparing shared-worktree stock Git vs shared-worktree `arks` vs coordinated `arks` worktrees + leases. Source: [Final `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json).*

## Multi-agent throughput (commits/s)

*Effective committed writes per second across `25`, `50`, and `100` concurrent agents on the same repository (`1.5` vCPU, `512 MiB` RAM cgroup cap). Source: [Final `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json).*

## Local repository contention details

All 9 waves passed `git fsck --full --strict` after the storm with **zero** orphan `.lock` or `.tmp` files:

| Workers | Mode | Succeeded | Success % | Lock errors | Ref CAS errors | Commits/s | p50 (ms) | p95 (ms) | `git fsck` |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---|
| 25 | Stock Git (shared worktree) | 2/25 | 8.0% | 20 | 0 | 18.27 | 61.38 | 77.74 | OK |
| 25 | `arks` (shared worktree) | 3/25 | 12.0% | 13 | 0 | 33.03 | 73.78 | 81.65 | OK |
| 25 | `arks` (worktrees + leases) | **25/25** | **100.0%** | **0** | **0** | **77.02** | 300.40 | 311.40 | OK |
| 50 | Stock Git (shared worktree) | 2/50 | 4.0% | 46 | 0 | 15.36 | 72.70 | 105.47 | OK |
| 50 | `arks` (shared worktree) | 3/50 | 6.0% | 42 | 2 | 18.40 | 117.93 | 134.08 | OK |
| 50 | `arks` (worktrees + leases) | **50/50** | **100.0%** | **0** | **0** | **71.94** | 587.90 | 660.81 | OK |
| 100 | Stock Git (shared worktree) | 4/100 | 4.0% | 95 | 0 | 12.47 | 133.68 | 265.87 | OK |
| 100 | `arks` (shared worktree) | 11/100 | 11.0% | 65 | 3 | 29.44 | 152.75 | 323.82 | OK |
| 100 | `arks` (worktrees + leases) | **100/100** | **100.0%** | **0** | **0** | **71.00** | 993.38 | 1305.03 | OK |

## HTTP saturation, Slowloris & 413 defense

`arks serve` was capped at `ARKS_HTTP_MAX_CONCURRENCY=64`, `ARKS_HTTP_MAX_BODY_BYTES=2 MiB`, and `ARKS_HTTP_HEADER_TIMEOUT_SECS=2`, then hit simultaneously by **320 concurrent clients** (5× cap: 48 Slowloris partial-header dribbles + 256 barrier-released HTTP Keep-Alive flood clients × 5 requests + 16 oversized raw and gzip-bomb payloads):

| Metric | Observed (Final) | Survival bar |
|---|---|---|
| **Flood HTTP responses** | `200`: **190** · `503`: **1,090** · unexpected 5xx: **0** | Bounded `503` backpressure, zero 500s |
| **`503` with `Retry-After: 1`** | **1,090 / 1,090 (100%)** | Every `503` carries `Retry-After` |
| **Slowloris eviction (`408`)** | **48 / 48 evicted with HTTP `408 Request Timeout`** (`0` completed `200`) | Cumulative header deadline enforced |
| **Oversized & gzip-bomb defense** | **16 / 16 blocked** (`413`: 1, `503`: 15, `200`: **0**) | Zero `200`s, no OOM spike |
| **Peak FDs / Threads / RSS** | `fd_peak=68` (`cap 64 + 4`), `threads_peak=66`, `rss_peak=10.6 MiB` | Exact atomic pre-spawn cap |
| **Post-storm recovery** | `/healthz` **200**, `fd_delta=0`, `git fsck` **OK** | Clean idle drain (`fd_delta <= 4`) |

## All-in-one Forge mixed write storm

A single `arks serve` instance was hit concurrently by **340 clients** across five protocols at once: 180 heterogeneous Forge writers (60 issues + 60 comments + 60 releases), 24 Smart-HTTP `git push` clients (12 disjoint branches + 12 racing `main`), 24 Git LFS `512 KiB` PUT/GET clients (half colliding OIDs), 16 in-process SSH `ls-remote` clients, and 96 concurrent JSON API/HTML readers:

| Workload | Observed (Final) | Integrity & durability |
|---|---|---|
| **Forge writes (`ForgeStoreTx`)** | `60/60` issues, `60/60` comments, `60/60` releases (`p95=1,266ms`, `p99=1,295ms`) | **0 lost updates** (`accepted == persisted`) |
| **Smart-HTTP `push`** | `12/12` disjoint branches + `3` fast-forward `main` + `9` expected non-FF rejects | **0 missing branches**, `git fsck` **OK** |
| **Git LFS Batch + PUT/GET** | **24 / 24** verified byte-for-byte SHA-256 | Zero corrupt objects, zero orphan `.tmp` |
| **In-process SSH + JSON reads** | **16 / 16** SSH `ls-remote` OK · **96 / 96** valid JSON reads | **0** corrupt/partial JSON responses |
| **Resource envelope** | `fd_peak=172`, `threads_peak=169`, `rss_peak=28.0 MiB`, post-storm **`fd_delta=0`** | `/healthz` **200**, **0** orphan locks/temps |

## Large monorepo (10,002 files) wall-clock (ms)

*Side-by-side wall-clock comparison on an identical 10,002-file monorepo (100 packages × 100 files + 4,000-line `xdiff` fixture + `2 MiB` binary payload) under a strict `--memory=512m` Docker cgroup cap (lower is faster). Source: [Final `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json).*

## Large monorepo & pack/xdiff memory cap

Both `arks` and stock Git ran identically generated 10,002-file repositories under `--memory=512m` (`--memory-swap=512m`) with post-operation `git fsck --full --strict` verification on both the working repo and bare clone. Populating Unix index stat fields (`dev`/`ino`/`uid`/`gid`), collapsing double-`stat()` syscalls, using dirent `file_type()` in untracked scans, and adding a clean-entry fast path in `diff` sped up `diff --stat` by **4.0×** (`216.4ms → 53.7ms`) and `status` by **2.0×** (`114.5ms → 56.6ms`):

| Operation | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | Notes |
|---|---:|---:|---:|---|
| Initial `add .` (10,002 files) | 2,161.3 | 2,749.9 | 1.27× | Writes full Unix stat cache (`ino`/`dev`/`uid`/`gid`) |
| Initial `commit` | 188.3 | **33.3** | **0.18×** | 5.7× faster tree write |
| `status --porcelain` (clean) | 25.2 | 56.6 | 2.24× | 2.0× faster than Wave 2 (`114.5ms`) |
| `status --porcelain` (50 dirty + 10 untracked) | 39.2 | 58.4 | 1.49× | Exact output parity with stock Git |
| `diff --stat` (50 dirty + 4,000-line `xdiff`) | 58.8 | **53.7** | **0.91×** | 4.0× faster than Wave 2 (`216.4ms`) |
| `diff` (full patch) | 89.7 | **68.9** | **0.77×** | 3.5× faster than Wave 2 (`238.0ms`) |
| Incremental `add` + `commit` | 313.6 | **99.2** | **0.32×** | Combined incremental round-trip |
| `repack -ad` | 1,072.4 | 1,183.3 | 1.10× | Passes `git fsck --full --strict` |
| `clone --bare` | 15.4 | **4.5** | **0.29×** | Passes `git fsck --full --strict` |

- **Peak child RSS:** `63.1 MiB` (`< 512 MiB` cap), zero OOM kills, zero orphan `.lock`/`.tmp` files.

## Chaos & failure injection

| Chaos test | Result (Final) | Observed behavior |
|---|---|---|
| **Abrupt `SIGKILL` (`-9`) ×3 mid-storm** | **PASS** | `86/86` HTTP-303-accepted issues persisted across 3 hard kills; valid `store.json`, `git fsck` OK, and **`orphan_tmps=0`** |
| **Disk-full `ENOSPC` (`16 MiB` tmpfs)** | **PASS** | `arks add` & `arks commit` failed closed (`rc=1`, zero signal crash); existing `README.md` and `.git` passed `git fsck --full --strict` once space was freed |
| **Low FD cap (`RLIMIT_NOFILE=128`, 180 sockets)** | **PASS** | `arks serve` logged rate-limited transient `EMFILE` (`os error 24`) backoff, stayed alive (`server_survived=True`), and recovered to `/healthz` **200** |
| **Live `SIGHUP` reload storm (×10 under 24 clients)** | **PASS** | **5,623 / 5,623** HTTP `200` responses (**0** client errors); server survived and `/healthz` returned `200` |

## Long-running endurance soak (5 min mixed load)

A single `arks serve` process ran continuously for **300.28s** under sustained heterogeneous load (8 Keep-Alive HTTP readers + 2 Forge writers + Smart-HTTP `push` + Git LFS PUT/GET + in-process SSH `ls-remote` + live `SIGHUP` reload every 30s) with 10s `/proc` telemetry sampling. Switching `store_cache()` to `Arc<ForgeStore>`, early-returning non-API paths, serving `GET` API requests lock-free, and streaming `/api/v1/*` JSON directly reduced Q4 p95 latency by **4.1×** (`4.89ms → 1.18ms`) and flattened RSS growth to **0.0 kB**:

| Metric | Observed (Final) | Endurance bar |
|---|---|---|
| **HTTP Keep-Alive reads** | **46,898 / 46,898** HTTP `200` (`0` 5xx, `0` corrupt JSON) | Zero unexpected errors |
| **Forge durable writes** | **1,308 / 1,308** (`654` issues + `654` comments, **`0` lost updates**) | `accepted == persisted` |
| **Push / LFS / SSH / `SIGHUP`** | `196/196` pushes · `196/196` LFS SHA-256 · `143/143` SSH · `9` live `SIGHUP`s | Zero errors across all protocols |
| **FD & thread stability** | `fd_before=5`, `fd_peak=14`, `fd_after=5` (**`fd_delta=0`**), `threads_peak=11` | No descriptor or thread leak |
| **Latency & RSS plateau** | `p95`: `1.52ms` (Q1) → **`1.18ms`** (Q4) · `RSS`: `13.7 MiB` (Q2) → **`13.4 MiB`** (Q4) (**`growth=0.0 kB`**, peak `13.9 MiB`) | Flat latency and flat RSS under growth |
| **Post-soak integrity** | `/healthz` **200**, `git fsck --full --strict` **OK**, `0` orphan locks/temps | Clean shutdown & intact repo |

## Hardening log (all 6 findings resolved)

Every finding surfaced across the baseline (`v1.2.0`) and expanded 10k-monorepo / endurance soak runs has been resolved, regression-tested, and verified at **`open_findings_count: 0`** ([final `findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/findings.json)):

| Priority | Status | Finding | Verified resolution |
|---|---|---|---|
| **P0** | **Resolved** | HTTP `accept()` exited on `EMFILE`/`ENFILE` (`os error 24`) under `RLIMIT_NOFILE=128` | Rate-limited 25ms backoff on transient accept errors + `thread::Builder::spawn` fail-closed; `RLIMIT_NOFILE=128` 180-socket storm survived & recovered `/healthz` 200 |
| **P1** | **Resolved** | Slowloris partial-header dribbles pinned concurrency slots without a cumulative deadline | Cumulative `ARKS_HTTP_HEADER_TIMEOUT_SECS` (default `10s`) returning `408 Request Timeout` (`Connection: close` + RFC 9112 §9.6 write shutdown); **48/48** Slowloris evicted |
| **P2** | **Resolved** | Pre-spawn concurrency check raced with worker-thread counter increment | Lock-free CAS slot reservation transferring RAII `ActiveConnGuard` before spawn; peak threads strictly clamped to `cap + 2` |
| **P3** | **Resolved** | Hard `SIGKILL` mid-write left dead-PID `.store.json.<pid>.<seq>.tmp` files behind | Safe startup & first-load dead-PID `.store.json.*.tmp` GC; post-`SIGKILL` ×3 `orphan_tmps=0` |
| **P2** | **Resolved** | 10k-file monorepo `status` (`3.53×`) and `diff` (`3.28×`) slower than stock Git due to zeroed Unix index stat fields and redundant `stat()` syscalls | Populated Unix `dev`/`ino`/`uid`/`gid` in `stage_blob_entry`, collapsed double-`stat()`, switched untracked walk to dirent `file_type()` + prefix buffer, and added clean-entry `diff` fast path (`diff --stat` `4.0×` faster → `0.91×` Git; `diff` `3.5×` faster → `0.77×` Git; `status` `2.0×` faster) |
| **P2** | **Resolved** | Unified API handler acquired exclusive `ForgeStore` write mutex and deep-cloned on every HTTP request (including `GET` and Web UI routes) | Early-returned non-API paths, switched `store_cache()` + 47 read handlers to lock-free `Arc<ForgeStore>` (`load_shared`), and streamed `/api/v1/*` JSON directly (`S6` Q4 p95 `4.89ms → 1.18ms`, RSS growth `+7.4 MiB → 0.0 kB`) |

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


