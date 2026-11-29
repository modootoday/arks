---
id: plan:root/20261129160000
title: Zero-findings overload stress & hardening goal directive (S1–S6 iterative convergence)
status: active
created: 2026-11-29T15:20:00Z
updated: 2026-11-29T15:20:00Z
tags:
  - goal-directive
  - stress
  - overload
  - chaos
  - hardening
  - resilience
  - docker
  - zero-findings
verify: manual
rel:
  depends_on:
    - sot:root/stress-overload-verification
    - sot:root/public-surface
    - sot:root/product-verification-clean-room
    - sot:root/autonomous-operation
    - sot:root/arks-self-host-server
    - plan:root/20261129150000
---

# Zero-findings overload stress & hardening goal directive

Normative execution directive for driving `arks` overload stress, saturation, and chaos findings to
**zero (`open_findings == 0`)** across all six stress scenarios (`S1`–`S6`) while keeping curated
`.spec/evidence/` receipts and public GitHub Pages / `README.md` documentation synchronized at every
iteration.

## Mission

Run the iterative **Stress → Triage → Fix → Re-verify (Docker cgroup) → Promote Evidence → Update Public Surface → Merge PR** loop until:

1. All baseline findings (`F1`–`F4` discovered against `arks v1.2.0` in
   `.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/`) are resolved and verified fixed
   in Docker cgroup-capped runs.
2. Phase 3 scenarios (`S4` 10,000-file monorepo memory/CPU cap stress and `S6` endurance soak) are
   implemented in `verify/stress/stress_runner.py` and executed under strict Docker cgroup caps.
3. Any new findings surfaced by `S4`, `S6`, or re-runs of `S1`/`S2`/`S3`/`S5` are fixed and
   re-verified in subsequent iterations until a full clean Docker run across **`S1`–`S6`** yields
   **`overall_pass: true`** and **`open_findings: 0`**.

## Baseline open findings (from `arks v1.2.0` receipt `20261129150802`)

| ID | Severity | Scenario | Root Cause (`file:line`) | Required Fix & Verification Bar |
|----|----------|----------|--------------------------|---------------------------------|
| **F1** | **P0** (crash) | `S5c` (`RLIMIT_NOFILE=128`) | `crates/arks-server/src/serve.rs:184,243` exits `serve_http_with_opts` / `spawn_loopback_with_opts` on `listener.accept()` `EMFILE`/`ENFILE` (`os error 24`), and `thread::spawn` panics on `EAGAIN`/`ENOMEM` | Handle transient `accept()` errors (`EMFILE`, `ENFILE`, `ECONNABORTED`, `ECONNRESET`, `EINTR`) with logged 25–50ms backoff without exiting the listener loop; use `thread::Builder::new().spawn(...)` returning `503` fail-closed on spawn exhaustion. Verify `S5c` `server_survived=true` & `post_recovery_healthz_200=true`. |
| **F2** | **P1** (DoS) | `S2` (Slowloris dribble) | `crates/arks-server/src/serve.rs:315,344-366` applies only a per-`read()` 30s timeout with no cumulative header deadline, allowing 48 Slowloris sockets to pin 75% of worker slots indefinitely | Enforce a cumulative header-read deadline (`ARKS_HTTP_HEADER_TIMEOUT_SECS`, default `10`s) in `handle_connection_io`; return `408 Request Timeout` (`Connection: close`) when exceeded. Verify Slowloris dribble is evicted (`408`/closed) instead of completing `200` past the deadline. |
| **F3** | **P2** (burst race) | `S2` (concurrency cap) | `crates/arks-server/src/serve.rs:252-267,299-311` checks `active_http_connections()` before spawning but increments inside the worker thread | Atomically reserve a concurrency slot (CAS loop) before `thread::Builder::spawn` and transfer `ActiveConnGuard` into the worker thread so burst arrivals never spawn excess threads above `ARKS_HTTP_MAX_CONCURRENCY`. |
| **F4** | **P3** (crash hygiene) | `S5a` (`SIGKILL` ×3) | `crates/arks-server/src/web_ui/store.rs:412` leaves `.store.json.<dead_pid>.<seq>.tmp` files after `SIGKILL` | Sweep stale `.store.json.<pid>.*.tmp` files belonging to non-running PIDs on server startup / store directory initialization without touching live-PID temp files or canonical `store.json`. Verify `S5a` post-restart `orphan_tmps == 0`. |

## Mandatory iterative execution loop

Execute waves sequentially on task-scoped `agy/<lane>/<slug>` branches (one concern per PR; Spec-first commit order):

### Wave 1 — Phase 4-A: Resolve baseline `F1`–`F4` (`Lane: L-serve`)
1. Implement fixes for `F1` (`EMFILE` durable accept + `thread::Builder::spawn` fail-closed), `F2`
   (cumulative header deadline `ARKS_HTTP_HEADER_TIMEOUT_SECS` + `408`), `F3` (atomic pre-spawn
   concurrency reservation), and `F4` (dead-PID `.store.json.*.tmp` startup GC).
2. Add deterministic Rust unit/integration tests in `crates/arks-server` covering every fix (`EMFILE`
   backoff/recovery, Slowloris `408` cutoff, exact concurrency reservation, dead-PID `.tmp` GC).
3. Tighten `verify/stress/stress_runner.py` `S2` Slowloris assertion (`ARKS_HTTP_HEADER_TIMEOUT_SECS=2`
   during S2, asserting Slowloris dribble exceeding 2s is evicted with `408`/close rather than pinning
   slots indefinitely) and `S5a` post-restart `orphan_tmps == 0`.
4. Build release binary (`cargo build -p arks --release`) and run full Docker cgroup benchmark:
   `bash verify/stress/run-stress-docker.sh --profile overload --arks-bin target/release/arks`.
5. Confirm `S1`, `S2`, `S3`, `S5` ALL PASS (`overall_pass: true`, `open_findings: 0` for Phase 1–2).
6. Run `python3 verify/stress/promote-receipt.py` to commit the new curated receipt under
   `.spec/evidence/` and regenerate `docs/_data/charts/stress-*.yml`, then update `docs/resilience.md`
   and `docs/operations.md` to mark `F1`–`F4` Resolved with exact receipt links.
7. Run `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `python3 verify/scripts/public-surface-drift-check.py --strict`, and
   `python3 -I verify/scripts/agy-governance-check.py gate`; open PR, pass CI, merge to `main`.

### Wave 2 — Phase 3: Expand harness to `S4` (10k monorepo) & `S6` (endurance soak) (`Lane: L-verify`)
1. Implement **`S4`** in `verify/stress/stress_runner.py`:
   - Generate a deterministic 10,000-file repository (`100` directories × `100` files, multi-commit
     history + large binary/text diffs) inside a strict cgroup cap (`--memory=512m --cpus=1.5`).
   - Stress `arks status`, `arks diff`, `arks add`, `arks commit`, `arks gc`/`repack`, and
     `arks clone`/`fetch` against stock `git`, recording wall-clock, peak RSS (must stay below cgroup
     OOM), and `git fsck --full --strict`.
2. Implement **`S6`** in `verify/stress/stress_runner.py`:
   - Sustained mixed soak (`--soak-minutes`, default `10`m in `overload`, `30`m in `endurance`)
     combining Smart HTTP fetch/push, Forge writes/reads, LFS, and periodic `SIGHUP` reloads.
   - Sample RSS, open FDs, threads, and p95 latency every 10s; assert zero monotonic FD leak
     (`fd_delta <= 4`), bounded RSS plateau (no unbounded linear growth), and `git fsck` OK.
3. Run full Docker cgroup suite across **`s1,s2,s3,s4,s5,s6`** against the newly built binary.
4. Promote the curated receipt under `.spec/evidence/` and update `docs/resilience.md` +
   `docs/_data/charts/`.

### Wave 3..N — Phase 4-B: Converge to zero findings (`open_findings == 0`)
1. If `S4`, `S6`, or any re-run of `S1`–`S5` surfaces any new finding (`P0`–`P3`), log it in the
   promoted `findings.json`, fix it in a focused PR with regression tests, re-run the full Docker
   cgroup suite (`s1,s2,s3,s4,s5,s6`), re-promote evidence, and refresh public docs.
2. Repeat Wave 3 until a single uninterrupted Docker cgroup run executes **`S1`–`S6`** with:
   - `overall_pass == true`
   - `open_findings == 0` (`P0 == 0`, `P1 == 0`, `P2 == 0`, `P3 == 0`)
   - `git fsck --full --strict` exit `0` on every touched repository
   - `fd_delta == 0` (or `<= 4` per SoT) after idle drain
   - `python3 verify/scripts/public-surface-drift-check.py --strict` PASS (`0` errors, `0` warnings)
   - Full GitHub Actions CI (`lint`, `msrv (1.88)`, `test` Linux/macOS/Windows, `Public surface`, `History`) PASS on `main`.

## Non-negotiable guardrails

1. **Never relax a survival invariant** to manufacture PASS. Fix the product or report the finding honestly.
2. **Never fabricate PASS or skip Docker.** Host timings are advisory; all promoted receipts MUST come from `in_docker: true` cgroup-capped runs.
3. **English-only in repo** (zero Hangul in `.spec/`, `docs/`, `verify/`, `crates/`, commits, PRs); chat summaries to the owner stay in Korean.
4. **Halt safely on host exhaustion:** If host RAM/disk threatens stability during `S4`/`S6`, halt cleanly, record the exact threshold in evidence, and report before retrying.
5. **Preserve MSRV `1.88` and zero-subprocess/zero-`gix`/zero-CELIR boundaries** across all Rust edits.
6. **Public-surface honesty:** Never add blanket "faster than Git" claims or internal Specfold gate codes (`G*`, `M*`, `B*`, `PF5`, `FS*`) into `docs/` or `README.md`.
