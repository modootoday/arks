---
id: plan:root/20261129054000
title: Performance Round 1 — CLI hot-path & Forge server cache/TCP optimization plan (U1–U4)
status: archived
created: 2026-11-29T05:40:00Z
updated: 2026-11-29T05:40:00Z
tags: [plan, performance, hotpath, server-cache]
rel:
  implements:
    - sot:root/v1-5-0-perf-hotpath-and-server-cache
---

# Performance Round 1 — CLI hot-path & Forge server cache/TCP optimization plan (U1–U4)

1. **Wave 0 (Spec-First) — DONE (PR #198):** Merged SoT [[sot:root/v1-5-0-perf-hotpath-and-server-cache]] and this plan first.
2. **Wave 1 (U1 + U2 + U3 Implementation & Regression Tests) — DONE (PR #199):**
   - **U1:** Optimized `stat_change` & `myers` (empty/equal fast-paths, prefix/suffix trim) in `crates/arks/src/cmd/unified_diff.rs`; replaced full `tree_map` check with O(1) parent tree OID comparison in `crates/arks/src/cmd/commit.rs`; memoized `abbrev_hex` per OID in `crates/arks/src/cmd/history.rs::cmd_reflog`.
   - **U2:** Added `(mtime, len)`-validated `RwLock` cache for `ForgeStore::load` in `crates/arks-server/src/web_ui/store.rs`; added stamp-gated fast-path in `sync_global_auth_into_repo` (`multi_repo.rs`); added `TCP_NODELAY`, single-buffer response write (`<= 64 KiB`), and `O(N)` header scan in `crates/arks-server/src/serve.rs`; added 26th E2E test `serve_v150_cached_reads_256_concurrent_and_interleaved_writes`.
   - **U3:** Fixed `init_args` in `verify/gates/g016-journey-compare/tests/journey_compare.rs` and cleared 3 dead-code warnings.
3. **Wave 2 (U4 Docker Clean-Room Before/After Measurement, Receipt, Nightly CI & Promotion) — DONE:**
   - Ran `run-g016-journey-compare.sh` (19/19 faster than stock Git 2.39.5, `0.17x–0.73x`) and `verify/scripts/run-v150-perf-hotpath-and-server-cache-cleanroom.sh` (`commit 4x640`: `4.99ms` vs `git 9.34ms`, `reflog 2000`: `4.49ms` vs `git 7.51ms`) in Docker `arks-verify-m1:0.1.0`, landed receipt in `.spec/evidence/20261129060000-v1-5-0-perf-round1/`, wired into `.github/workflows/nightly-cleanroom.yml`, promoted SoT to **Verified (Docker)**, and updated `docs/completion.md`.
