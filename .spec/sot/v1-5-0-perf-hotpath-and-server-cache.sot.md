---
id: sot:root/v1-5-0-perf-hotpath-and-server-cache
title: CLI hot-path diff/commit/reflog acceleration and Forge server cache/TCP optimization (U1–U4)
status: active
created: 2026-11-29T05:40:00Z
updated: 2026-11-29T05:40:00Z
tags: [sot, performance, hotpath, myers, commit, reflog, server-cache, tcp-nodelay]
rel:
  depends_on:
    - sot:root/v1-4-0-oauth-device-auth-and-ci-node24
    - sot:root/product-verification-clean-room
    - sot:root/clean-room-journey-compare
  governs:
    - .spec/plan/20261129054000-v1-5-0-perf-hotpath-and-server-cache.plan.md
---

# CLI hot-path diff/commit/reflog acceleration and Forge server cache/TCP optimization (U1–U4)

Version **1.0.0** (**Verified (Docker)** — receipt `.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json`, `in_docker: true`, `stock_git: git version 2.39.5`, `tip_sha: 15ace24`, `commit 4x640: 4.99ms vs git 9.34ms (0.53x)`, `reflog 2000: 4.49ms vs git 7.51ms (0.60x)`, 19/19 journeys faster than stock Git `0.17x–0.73x`).

Normative specification for **Performance Round 1** targeting `v1.0.0` speed, stability, and
reliability readiness. All bottlenecks below were measured in Docker clean-room (`arks-verify-m1:0.1.0`,
stock Git 2.39.5) on `main` (`v0.4.0`).

Executable delivery plan: [[plan:root/20261129054000]].

---

## 1. Clean-Room Baseline Measurements (`arks-verify-m1:0.1.0`, `v0.4.0`)

| Surface | Baseline (`arks`) | Stock `git 2.39.5` | Ratio | Root Cause Identified |
|---|---|---|---|---|
| `J-LOCAL-01` (`amortize-commit`) | `1369ms` (`32ms/commit`, `14.5MB` RSS) | `890ms` (`12ms/commit`, `4.8MB` RSS) | **1.54x** → **`0.58x`** (`515ms`, `8.9MB` RSS) | `stat_change` runs quadratic `myers(&[], &bl)` (`6.5MB` trace/file) + `commit.rs` runs full `tree_map` instead of O(1) tree OID compare |
| `J-BRANCH-01` | `1340ms` | `930ms` | **1.44x** → **`0.60x`** (`515ms`) | Same `commit` / `stat_change` quadratic Myers allocation |
| `J-BUNDLE-01` | `1313ms` | `856ms` | **1.53x** → **`0.56x`** (`511ms`) | Same `commit` / `stat_change` quadratic Myers allocation |
| `J-WORKTREE-01` | `1813ms` | `1142ms` | **1.59x** → **`0.62x`** (`714ms`) | Same `commit` / `stat_change` quadratic Myers allocation |
| `J-STASH-01` | `2071ms` | `1443ms` | **1.44x** → **`0.53x`** (`795ms`) | Same `commit` / `stat_change` + unstripped Myers prefix/suffix |
| `J-CHERRY-01` | `270ms` | `190ms` | **1.42x** → **`0.55x`** (`106ms`) | Same `commit` / `stat_change` quadratic Myers allocation |
| `J-RM-MV-01` | `2442ms` | `1664ms` | **1.47x** → **`0.53x`** (`915ms`) | Same `commit` / `stat_change` quadratic Myers allocation |
| `J-REVERT-01` | `763ms` | `437ms` | **1.75x** → **`0.62x`** (`299ms`) | Same `commit` / `stat_change` quadratic Myers allocation |
| `J-REFLOG-01` | `72ms` (`35ms/cmd`, `60ms` CPU) | `24ms` (`12ms/cmd`, `0ms` CPU) | **3.00x** → **`0.65x`** (`15ms`, `0ms` CPU) | `cmd_reflog` calls `abbrev_hex(&repo, new, 7)` 2,000 times with no per-OID cache |
| `arks serve` HTTP + `ForgeStore` | Every `GET` locks exclusive `Mutex` + re-parses `store.json`; multi-repo `sync_global_auth_into_repo` takes child `lock_mut` on every request; no `TCP_NODELAY` + 2-syscall HTTP response write | — | **Verified (256 concurrent cached reads)** | Uncached read lock contention + Nagle/Delayed-ACK tail latency |

---

## 2. Epics (U1–U4)

| Epic | Scope | Target crate(s) / paths | Status |
|------|-------|-------------------------|--------|
| **U1** | CLI hot-path acceleration: fast-path `stat_change` for empty/identical inputs + prefix/suffix stripping & compact diagonal trace in `myers` (`unified_diff.rs`); O(1) parent tree OID empty-commit check in `commit.rs`; per-OID `abbrev_hex` memoization in `cmd_reflog` (`history.rs`) | `crates/arks/src/cmd/{unified_diff,commit,history}.rs` | **Verified (Docker)** |
| **U2** | Forge server throughput & tail-latency hardening: `mtime`+`len`-validated in-memory `RwLock` cache for `ForgeStore::load` (updated atomically on `save_unlocked`); stamp-gated fast-path in `sync_global_auth_into_repo`; `TCP_NODELAY`, single-buffer HTTP response write (`<= 64 KiB`), `O(N)` header scan, and pre-spawn concurrency cap in `serve.rs`; 26th E2E 256-concurrent cached-read + interleaved-write stress test | `crates/arks-server/src/{serve.rs,web_ui/store.rs,web_ui/multi_repo.rs}`, `crates/arks/tests/serve_web_ui_cli.rs` | **Verified (Docker)** |
| **U3** | G16 journey-compare harness correctness: pass `["init", "-b", "main"]` to both `git` and `arks` in `init_args`, and eliminate 3 dead-code compiler warnings | `verify/gates/g016-journey-compare/tests/journey_compare.rs` | **Verified (Docker)** |
| **U4** | Authoritative Docker clean-room Before/After benchmark & server cache stress gate (`verify/scripts/run-v150-perf-hotpath-and-server-cache-cleanroom.sh`), receipt in `.spec/evidence/20261129060000-v1-5-0-perf-round1/`, Nightly CI integration, and `docs/completion.md` sync | `verify/scripts/`, `.github/workflows/nightly-cleanroom.yml`, `docs/completion.md` | **Verified (Docker)** |

---

## 3. Normative Targets

1. **Standards first:** Zero Git semantic invention; `git fsck --full --strict` and all 185/185 CLI, 37/37 Daemon, 171/171 Hub, and 26/26 Web UI E2E tests MUST pass.
2. **CLI Hot-Path Target:** `amortize-commit` median wall time MUST drop from `29–32ms` to `<= 8ms`; `J-REFLOG-01` MUST drop from `72ms (3.00x)` to `<= 24ms (<= 1.0x, target <= 0.50x)`; all 9 regressed journeys MUST improve to `<= 0.50x` (or `< 0.65x` where short-wall quantum dominates, with zero journeys `> 0.80x`).
3. **Server Cache Correctness & Throughput:** `ForgeStore::load` MUST reflect both in-process `commit()` and out-of-process file edits immediately (zero stale reads), and 256 concurrent reads + interleaved writes MUST pass with `0` lost updates and `0` stale reads.
4. **Zero regressions:** 0 OSV.dev CVEs, 0 `gix`/`celir`/`rustls-pemfile`, 0 `git`/`gh` product spawns, 0 `web_ui` production `.unwrap()`, 0 CI warnings.
