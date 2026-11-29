---
id: plan:root/20261129054000
title: Performance Round 1 — CLI hot-path & Forge server cache/TCP optimization plan (U1–U4)
status: active
created: 2026-11-29T05:40:00Z
updated: 2026-11-29T05:40:00Z
tags: [plan, performance, hotpath, server-cache]
rel:
  implements:
    - sot:root/v1-5-0-perf-hotpath-and-server-cache
---

# Performance Round 1 — CLI hot-path & Forge server cache/TCP optimization plan (U1–U4)

1. **Wave 0 (Spec-First):** Merge SoT [[sot:root/v1-5-0-perf-hotpath-and-server-cache]] and this plan first.
2. **Wave 1 (U1 + U2 + U3 Implementation & Regression Tests):**
   - **U1:** Optimize `stat_change` & `myers` (empty/equal fast-paths, prefix/suffix trim, compact trace) in `crates/arks/src/cmd/unified_diff.rs`; replace full `tree_map` check with O(1) parent tree OID comparison in `crates/arks/src/cmd/commit.rs`; memoize `abbrev_hex` per OID in `crates/arks/src/cmd/history.rs::cmd_reflog`.
   - **U2:** Add `(mtime, len)`-validated `RwLock` cache for `ForgeStore::load` in `crates/arks-server/src/web_ui/store.rs`; add stamp-gated fast-path in `sync_global_auth_into_repo` (`multi_repo.rs`); add `TCP_NODELAY`, single-buffer response write (`<= 64 KiB`), `O(N)` header scan, and pre-spawn concurrency cap in `crates/arks-server/src/serve.rs`; add 26th E2E test `serve_v150_cached_reads_256_concurrent_and_interleaved_writes` in `crates/arks/tests/serve_web_ui_cli.rs`.
   - **U3:** Fix `init_args` in `verify/gates/g016-journey-compare/tests/journey_compare.rs` and clean up 3 dead-code warnings.
3. **Wave 2 (U4 Docker Clean-Room Before/After Measurement, Receipt, Nightly CI & Promotion):**
   - Run `run-g016-journey-compare.sh` and `verify/scripts/run-v150-perf-hotpath-and-server-cache-cleanroom.sh` in Docker `arks-verify-m1:0.1.0`, land receipt in `.spec/evidence/20261129060000-v1-5-0-perf-round1/`, wire into `.github/workflows/nightly-cleanroom.yml`, promote SoT to **Verified (Docker)**, update `docs/completion.md`, and verify live Nightly CI GREEN with 0 warnings.
