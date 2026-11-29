---
type: plan
title: "v1.6.0 Performance Round 2 Execution Plan (W1-W4)"
status: archived
sot: v1-6-0-diff-zero-alloc-atomic-tmp-and-keepalive
created: 2026-11-29
updated: 2026-11-29
---

# v1.6.0 Performance Round 2 Execution Plan (W1-W4)

## Waves

1. **Wave 0 (`agy/gov/v160-perf-round2-spec`):**
   - Land SoT `v1-6-0-diff-zero-alloc-atomic-tmp-and-keepalive.sot.md` and this plan.
   - Verify `public-surface-drift-check.py` (0 errors, 0 warnings) and merge via 3-OS CI.

2. **Wave 1 (`agy/perf/v160-w1-w3-diff-tmp-keepalive`):**
   - **W1 (`crates/arks/src/cmd/diffcore/xdiff.rs`):** Zero-alloc `Cow<'a, [u8]>` in `LineOpts::key`, pre-intern common prefix/suffix trim in `diff_lines`, compact Myers trace slices (`2*d + 1`), unit tests covering whitespace flags + Myers/Patience/Histogram parity.
   - **W2 (`arks-lease`, `arks-object`, `arks-server/src/lfs.rs`, `arks-remote/src/wallet.rs`, `arks/src/cmd/ergonomics.rs`):** Unique atomic temp files (`<name>.<pid>.<seq>.tmp`), `sync_all` in `durable.rs`, Windows `PermissionDenied` rename retry, idempotent content-addressed rename handling, 32-thread concurrency regression tests.
   - **W3 (`crates/arks-server/src/serve.rs`, `crates/arks/tests/serve_web_ui_cli.rs`):** Pre-spawn concurrency fast-reject `503`, bounded HTTP/1.1 Keep-Alive (64 reqs/conn, 5s idle timeout), gzip decompression `max_http_body_bytes()` cap (`413`), E2E test `serve_v160_keepalive_reuse_and_256_soak_fd_stable` (`fd_delta == 0`).
   - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, targeted tests, and Docker `G16` After measurement; merge via 3-OS CI.

3. **Wave 2 (`agy/verify/v160-w4-perf-round2-receipt`):**
   - Add and run `verify/scripts/run-v160-perf-round2-cleanroom.sh` inside Docker `arks-verify-m1:0.1.0`.
   - Land receipt in `.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json`.
   - Wire into `.github/workflows/nightly-cleanroom.yml`, promote SoT to `Verified (Docker)`, update `docs/completion.md`, and merge via 3-OS CI.
   - Trigger and verify live Nightly CI run GREEN with 0 warnings.
