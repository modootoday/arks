---
type: sot
title: "v1.6.0 Performance Round 2: Zero-Alloc xdiff, Unique Atomic Temp Writes, and HTTP/1.1 Keep-Alive"
status: Verified (Docker)
version: 1.6.0
created: 2026-11-29
updated: 2026-12-24
---

# v1.6.0 Performance Round 2: Zero-Alloc `xdiff`, Unique Atomic Temp Writes, and HTTP/1.1 Keep-Alive

## Context & Measured Baseline (Main `3624020`, Docker Clean-Room `arks-verify-m1:0.1.0`)

Following Performance Round 1 (`v1.5.0`, PRs #198-#200), all 19/19 journeys in `G16` run faster than stock `git 2.39.5` (`0.17x-0.73x`). A fresh 8-axis audit on `main` (`3624020`) identified three concrete P0/P1 performance, concurrency, and stability targets:

1. **W1 — `xdiff` per-line heap allocation and full-vector Myers trace cloning (`crates/arks/src/cmd/diffcore/xdiff.rs`):**
   - Baseline `J-DIFF-01`: `arks diff` step `21ms` vs stock `git diff` `15ms` (`1.40x`); `diff-2` `18ms` vs `12ms`.
   - `LineOpts::key(&self, line: &[u8]) -> Vec<u8>` allocates a heap `Vec<u8>` for every single line of both files even when no whitespace-ignore flags are set.
   - `diff_lines` hashes and interns identical leading/trailing lines before trimming common prefix/suffix.
   - `xdiff::myers` clones the entire `2 * max + 3` vector (`O(D * (N + M))` memory and memcpy) on every edit distance step `d`, instead of storing only the active slice `[-d..=d]`.
2. **W2 — Static non-unique `.tmp` filename races across 5 durable write paths (P0 multi-agent concurrency & crash-consistency):**
   - `crates/arks-lease/src/durable.rs` (`self.path.with_extension("json.tmp")`)
   - `crates/arks-object/src/lib.rs` (`path.with_extension("tmp")`)
   - `crates/arks-server/src/lfs.rs` (`dst.with_extension("tmp")`)
   - `crates/arks-remote/src/wallet.rs` (`path.with_extension("cred.tmp")`)
   - `crates/arks/src/cmd/ergonomics.rs` (`store_path.with_extension("json.migrate.tmp")`)
   - Under concurrent multi-agent writes to the same target (e.g., 32-thread `DurableLeaseStore::save`, concurrent identical loose-object writes, or concurrent same-OID LFS `PUT`s), colliding on a static `.tmp` filename can interleave bytes or trigger spurious `ENOENT` on `fs::rename`, and lacks `sync_all`, error cleanup, and Windows `PermissionDenied` rename retry.
3. **W3 — `arks-server` pre-spawn connection cap, HTTP/1.1 Keep-Alive, and gzip decompression bound (`crates/arks-server/src/serve.rs`):**
   - Accept loops (`serve_http_with_opts`, `spawn_loopback_with_opts`) spawn an OS thread before checking `active_http_connections() >= max_http_concurrency()`.
   - Every HTTP request unconditionally sends `Connection: close` and tears down the TCP/TLS connection, preventing connection reuse for multi-request clients, proxies, and browsers.
   - Gzip request body decoding (`GzDecoder::read_to_end`) lacked an explicit `max_http_body_bytes()` upper bound, permitting a small compressed payload to expand unboundedly in memory.

## Normative Requirements

### W1 — Zero-Allocation `xdiff` Fast Path & Compact Myers Trace
- `LineOpts::key<'a>(&self, line: &'a [u8]) -> Cow<'a, [u8]>` MUST return `Cow::Borrowed(line)` with zero heap allocations when `ignore_all_space`, `ignore_space_change`, `ignore_space_at_eol`, and `ignore_cr_at_eol` are all `false`.
- For `Myers` and `Minimal` without an ignore option, `diff_lines` MUST leave the lines that are equal at both ends out of `HashMap` line interning. `Histogram`, `Patience`, and anchored diffs MUST intern every line: they split at lines by how often a line occurs in the whole file, so the equal lines at the ends count as well.
- The Myers search (`crates/arks/src/cmd/diffcore/shortest.rs`) MUST run from both ends of the compared lines and keep one array of path ends per direction. It MUST NOT store a trace per step.
- Exact Git diff output compatibility MUST be preserved across all whitespace flags and diff algorithms.

### W2 — Unique Atomic Temp Files & Multi-Agent Contention Durability
- All five write paths (`arks-lease/src/durable.rs`, `arks-object/src/lib.rs`, `arks-server/src/lfs.rs`, `arks-remote/src/wallet.rs`, `arks/src/cmd/ergonomics.rs`) MUST write to a unique sibling temp file (`<name>.<pid>.<seq>.tmp`), clean up the temp file on write/rename error, and use Windows-safe retry on transient `PermissionDenied` rename races for mutable targets (`durable.rs`, `wallet.rs`, `ergonomics.rs`).
- Content-addressed immutable targets (`arks-object/src/lib.rs`, `arks-server/src/lfs.rs`) MUST treat a concurrent writer winning the rename race (when `dst.is_file()` after rename error or before rename) as idempotent success while removing the loser's unique temp file.
- `arks-lease/src/durable.rs` MUST `sync_all()` the temp file prior to atomic rename.
- Regression tests MUST prove 32-thread concurrent `DurableLeaseStore::save`, 32-thread concurrent identical-OID `write_loose_object`, and 16-thread concurrent identical-OID LFS `PUT` complete with zero errors, zero corruption, and zero leftover `.tmp` files.

### W3 — Pre-Spawn Concurrency Cap, Bounded HTTP/1.1 Keep-Alive, & Gzip Bomb Cap
- `serve_http_with_opts` and `spawn_loopback_with_opts` MUST check `active_http_connections() >= max_http_concurrency()` before spawning a worker thread and fast-reject excess connections with `503 Service Unavailable` + `Retry-After: 1`.
- `handle_connection_io` MUST support bounded HTTP/1.1 Keep-Alive (up to 64 requests per connection, 5-second idle read timeout between requests) when the client uses `HTTP/1.1` without `Connection: close` (or explicitly requests `Connection: keep-alive`), while closing immediately when `Connection: close` is sent or `HTTP/1.0` without `keep-alive` is used.
- Gzip request body decoding MUST cap decompressed output at `max_http_body_bytes()` and return `413 Payload Too Large` if exceeded.
- An E2E test (`serve_v160_keepalive_reuse_and_256_soak_fd_stable`) MUST verify multiple HTTP/1.1 requests on a single persistent TCP socket, gzip decompression cap (`413`), and 256-request Keep-Alive soak with `fd_delta == 0`.

### W4 — Authoritative Docker Clean-Room Verification & Promotion
- `verify/scripts/run-v160-perf-round2-cleanroom.sh` MUST execute inside `arks-verify-m1:0.1.0` and emit a JSON receipt under `.spec/evidence/20261129064500-v1-6-0-perf-round2/` verifying:
  - `in_docker: true`, `zero_gix: true`, `zero_celir: true`, `zero_external_cdn: true`
  - W1 `xdiff` micro-bench faster than stock `git 2.39.5` diff
  - W2 32-thread `arks-lease` + `arks-object` + `arks-server` LFS contention tests PASS
  - W3 `serve_v160_keepalive_reuse_and_256_soak_fd_stable` PASS (`fd_delta == 0`)
- `.github/workflows/nightly-cleanroom.yml` MUST include the `v1.6.0` clean-room step.
- Upon green clean-room receipt, this SoT promotes to `Verified (Docker)`.
