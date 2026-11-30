---
title: Performance
description: Clean-room git vs arks timings — parallelism evidence, not slogans
nav_order: 60
sections:
  - read
  - scale-bench
  - {c: chart, name: scale-bench-ratios, type: bar, horizontal: true, data: scale-bench-24-ratios}
  - {c: chart, name: kinetic-concurrency, type: bar, horizontal: true, data: v2-kinetic-concurrency}
  - hotpath-rounds
  - {c: chart, name: hotpath-ratios, type: bar, horizontal: true, data: perf-hotpath-ratios}
  - bars
  - {c: chart, name: medians, type: bar, data: m18-journey-ms}
  - {c: chart, name: ratios, type: bar, horizontal: true, data: m18-ratios}
  - {c: chart, name: hardlink-ratios, type: bar, horizontal: true, data: m19-hardlink-ratios}
  - summary
  - docker
  - {c: cta, name: next}
---

# Performance

Side-by-side timings for stock **Git** vs **arks** come from Docker **clean-room verification** used by maintainers. Prefer reading them as **wall-clock evidence on shared journeys** that matter under parallel / multi-session load — not as a product brochure slogan, and **not** how end users run arks.

You run the **native** `arks` CLI on your machine. Docker is the verification venue only.

> [!WARNING]
> This page does **not** advertise a blanket “faster than Git” claim. Cite the receipt when you quote a number. Host laptop timings are advisory only — they are not product-verified. Absolute milliseconds change when seeds grow; **ratios** are the honest compare.

## How to read these numbers

- **Motive link:** Faster single journeys do not by themselves prove contention relief; they are receipts that the native engine stays competitive on the allow-list while concurrency work proceeds elsewhere ([Concurrent sessions](../concurrent-sessions/)).
- **Venue:** pinned clean-room image; in-image stock Git **2.39.5** vs release-profile `arks`.
- **Aggregation:** median wall-clock over 3 iterations (`median_p95`).
- **Ratio:** `arks_median / git_median`. Values below `1.0` mean arks used less wall-clock on that fixture.
- **Bars:** ≤ **0.8×** on every shared journey is the broad measured bar (**19/19**). ≤ **0.5×** is the stricter bar — reached across **19/19** journeys in the latest sole-Docker hardlink run ([hardlink receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19): `ALIAS` **0.4926**, `REVERT` **0.4227**). Earlier PATH/`exec` alias runs reached 18/19 ≤0.5× ([alias PATH/`exec` receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g7-g19-alias-path-exec), `REVERT` **0.4943**, `ALIAS` **0.5489**; all **19/19** ≤0.8×) and historical 8/8 on the original subset ([historical 8/8 receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110142500-g19-remeasure-pf5-8of8)).

Carrying receipts:

- [Sole-Docker hardlink receipt (19/19 ≤0.5×)](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19) — latest stricter ≤0.5× clean-room run
- [Alias PATH/`exec` clean-room receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g7-g19-alias-path-exec) — prior PATH/`exec` alias run (18/19 ≤0.5×, 19/19 ≤0.8×)
- [Full clean-room matrix re-evaluation](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110224814-full-cleanroom-matrix) — full matrix re-evaluation
- [Historical 8/8 remeasure receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110142500-g19-remeasure-pf5-8of8) — baseline charts below
- [Prior 8/8 carrying receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110131600-g19-remeasure-875359e-pf5-8of8)
- [Historical progressive ≤0.5× set](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261109143000-m18-pf4-3-g19-exit)
- [Full shared-journey baseline (19/19 ≤0.8×)](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261109090000-m17-exit-g19-measured-19)
- [Alias amortization notes (historical 7/8)](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111001400-fw-pf5-na-amortization-g19-7of8)
- Journey catalog notes: [verify/matrices/matrix-g016-journey-compare.md](https://github.com/modootoday/arks/blob/main/verify/matrices/matrix-g016-journey-compare.md)

## Scale benchmark (10k monorepo & 1,000-commit deep history)

Inside a cgroup-capped Docker container (`--cpus=2 --memory=768m`, stock Git **2.43.0**), `arks v1.3.0` was benchmarked across **24 large-scale workloads** (16 operations on a 10,002-file monorepo + 8 operations on a 1,000-commit packed history) with `git fsck` + `git verify-pack` integrity checks:

| Metric | `v1.2.0` baseline | `v1.3.0` final | Highlight |
|---|---:|---:|---|
| **Workloads `≤ 1.00×` Git 2.43.0** | `4 / 24` | **`22 / 24`** | `0 / 24` above `1.20×` (max `1.03×`) |
| **Geometric mean ratio (`arks`/`git`)** | `3.011×` | **`0.697×`** | **4.3×** overall speedup |
| **`log --oneline` (all 1,000 packed commits)** | `62.31×` (`1,013.7ms`) | **`0.71×` (`13.1ms`)** | **77×** faster via random-access `.idx` v2 + `commit-graph` |
| **`repack -ad` (1,000 commits) pack size** | `8.68×` (`5,608 KB`) | **`0.98×` (`637 KB`)** | Smaller than stock Git (`653 KB`) via `OBJ_OFS_DELTA` |
| **`repack -ad` (10k loose files) wall-clock** | `5.91×` | **`0.29×`** | Reusable `DeltaIndex` + parallel deflate (`961 KB` vs `1,331 KB`) |
| **`checkout` (10k worktree)** | `3.35×` | **`0.51×–0.52×`** | `TREE` cache-tree + parallel `preload-index` + `O(changed)` switch |
| **Peak child RSS** | `42.4 MiB` | **`21.9 MiB`** | Well under `256 MiB` limit (`git fsck` + `verify-pack` PASS) |

Evidence: [final 24-workload report](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/report.md) · [final `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/receipt.json) · [baseline report](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129171427-v1-2-0-scale-bench-baseline/report.md). Reproduce locally with `bash verify/bench/run-scale-docker.sh`.

## Scale benchmark ratios (arks / Git 2.43.0)

*Lower ratio = less wall-clock time for `arks` (`1.0×` = parity). Selected 12 of 24 Docker cgroup workloads from the `v1.3.0` [scale benchmark receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/report.md).*

## Kinetic Mode multi-agent concurrency (`v2.0`, Docker clean-room)

*Concurrent agents / OS processes succeeding on the first attempt with zero lost operations, zero push-race rejects, and zero workspace leaks across Docker clean-room receipts ([100-agent WS](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129170000-v200-g44-100agent-workspace-scale/receipt.json) · [64-proc MVCC](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162500-v200-g42-algebraic-mvcc-stress/receipt.json) · [32-agent push --onto](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129172000-v200-g46-fabric-push-onto/receipt.json) · [24-agent swarm](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129182000-v200-g48-autonomous-swarm-e2e/receipt.json)).*

## Recent hot-path & server optimization rounds

Targeted clean-room optimization rounds (Docker against stock Git **2.39.5**) accelerated CLI hot paths, hardened multi-agent atomic file durability, and improved `arks serve` throughput:

| Round | Optimization focus | Docker clean-room result | Receipt |
|---|---|---|---|
| **Round 1 — CLI hot paths & server cache** | O(N) `stat_change` fast-path + prefix/suffix-trimmed Myers diff, O(1) parent tree OID empty-commit check, per-OID `reflog` abbreviation cache; `(mtime, len)`-validated `ForgeStore` `RwLock` cache, `sync_global_auth` fast-path, `TCP_NODELAY`, and single-buffer HTTP writes | **19/19** journeys `0.17×–0.73×` vs stock Git; `commit 4×640`: **4.99ms** vs `9.34ms` (**0.53×**); `reflog 2000`: **4.49ms** vs `7.51ms` (**0.60×**); 256 concurrent cached `ForgeStore` reads + 16 interleaved writes (0 stale reads, 0 lost updates) | [Perf Round 1 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json) |
| **Round 2 — Zero-alloc `xdiff`, atomic `.tmp` & Keep-Alive** | `Cow`-borrowed zero-alloc `LineOpts::key`, prefix/suffix trimming & compact Myers trace in `xdiff`; unique sibling `.tmp` atomic writes across 5 durable/content-addressed paths; pre-spawn HTTP concurrency cap (`503 Retry-After: 1`), bounded HTTP/1.1 Keep-Alive (64 req/conn, 5s idle timeout), and gzip decompression cap (`413`) | 4,000-line `xdiff` byte-exact parity (`J-DIFF-01`: **273ms** vs `530ms`, **0.515×**); 32-thread `arks-lease` + 32-thread `arks-object` + 16-thread LFS `PUT` contention PASS; 256-request Keep-Alive soak **`fd_delta == 0`** | [Perf Round 2 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json) |

## Hot-path ratios (arks / Git 2.39.5)

*Lower ratio = less wall-clock time for `arks` in Docker clean-room (`arks_median / git_median`). Sources: [Round 1 `u1-bench.log`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/u1-bench.log) and [Round 2 `receipt.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json).*

## Claim bars (honesty)

| Target | Result | Evidence |
|--------|--------|----------|
| Full shared-journey suite ≤0.8× | **19/19** measured, N/A-free across clean-room runs | [hardlink receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19) · [alias PATH/`exec` receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111025200-g-ladder-g7-g19-alias-path-exec) |
| Stricter ≤0.5× bar | **19/19** in latest sole-Docker hardlink run (`ALIAS` **0.4926**, `REVERT` **0.4227**); prior PATH/`exec` run was 18/19 ≤0.5× (`ALIAS` **0.5489**) | [hardlink receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19) · [prior unblock](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111015154-pf5-revert-first-g19-unblock) · [historical 8/8](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110142500-g19-remeasure-pf5-8of8) |

## Median wall-clock (ms)

*Docker clean-room measurement — median ms (Git vs arks). Source: `.spec/evidence/20261110142500-g19-remeasure-pf5-8of8/`. Prefer ratios across receipts.*

## Ratio (arks / Git)

*Lower ratio = less wall-clock for arks on that clean-room fixture. Baseline ratio chart (`Clone HTTP` **0.1579**, [historical 8/8 receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110142500-g19-remeasure-pf5-8of8)).*

## Sole-Docker hardlink ratio (19/19 ≤0.5×)

*Latest sole-Docker hardlink clean-room run ([hardlink receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19)): all **19/19** journeys stay at or below 0.5× median wall-clock (`ALIAS` 0.4926, `REVERT` 0.4227).*

## Summary

All 19 shared journeys meet the ≤0.8× wall-clock bar, the latest sole-Docker hardlink run keeps all 19/19 at or below 0.5×, and the `v1.3.0` 24-workload scale suite puts **22/24** monorepo and deep-history workloads at or below `1.00×` stock Git 2.43.0 (`0.697×` geomean). Absolute milliseconds are not comparable across seed or receipt generations without reading the receipt. Clone HTTP runs through the native `arks` HTTP server with pack reuse.

**Kinetic Mode (`v2.0`) scale & concurrency receipts:** Inside Docker clean-room (`arks-verify-m1:0.1.0`, stock Git `2.39.5`), Kinetic Mode verified **100/100** concurrent isolated agent workspaces (80 Tier 1A in-memory + 20 Tier 1B CoW) over a 50,000-file repository (`0` contamination, `0` leaks), **100,000** synthetic commits / **20,000** `O(1)` `K-DAG` ancestry queries with Merkle `dirstate-v2`, **64** OS-process lock-free `K-Journal` MVCC writes (`0` lost ops), **32/32** concurrent first-attempt server-side `push --onto` lands (`0` retry rejects), and **24/24** autonomous swarm agents converging with SHA-256 attestations ([100-agent WS receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129170000-v200-g44-100agent-workspace-scale/receipt.json) · [100k K-DAG receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129170500-v200-g45-monorepo-kdag-scale/receipt.json) · [32-agent push --onto receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129172000-v200-g46-fabric-push-onto/receipt.json) · [post-v1.3.0 integrated receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json)).

For cgroup-capped multi-agent overload contention, 5× HTTP backpressure, 340-client Forge write storms, 10,002-file monorepo caps, 5-minute endurance soak, and chaos injection receipts (**6/6 suites PASS · 0 open findings**), see [Stress & resilience](../resilience/).

> [!NOTE]
> Charts track the clean-room timing receipts on disk. When a new comparative run lands under `.spec/evidence/`, update `_data/charts/` and this page together — never invent timings.

## Docker is for verification

| Audience | How arks runs |
|----------|----------------|
| **End users / developers trying the product** | Native `arks` binary (`cargo build -p arks --release` or an installed binary on `PATH`) |
| **Maintainers proving claims** | Docker clean-room verification compose services (shared-journey functional compare and comparative timing suites) |

If a page ever sounded like “run arks in Docker,” that was verification framing, not the product runtime.

## Next

[Kinetic workspaces & scale](../kinetic-workspaces/) [Stress & resilience](../resilience/) [Concurrent sessions](../concurrent-sessions/) [Limits](../limits/) [Getting started](../getting-started/)
