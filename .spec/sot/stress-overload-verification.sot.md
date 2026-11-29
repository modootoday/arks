---
id: sot:root/stress-overload-verification
title: Overload-inevitable stress, backpressure, and chaos verification (S1–S6)
status: active
created: 2026-11-29T15:00:00Z
updated: 2026-11-29T15:00:00Z
tags: [stress, overload, chaos, backpressure, concurrency, docker, verification]
verify: manual
rel:
  depends_on:
    - sot:root/product-verification-clean-room
    - sot:root/lease-concurrency-intent
    - sot:root/arks-self-host-server
    - sot:root/autonomous-operation
    - sot:root/public-surface
  governs:
    - .spec/plan/20261129150000-stress-overload-harness.plan.md
    - verify/stress/Dockerfile
    - verify/stress/stress_runner.py
    - verify/stress/run-stress-docker.sh
---

# Overload-inevitable stress, backpressure, and chaos verification (S1–S6)

Version **0.1.0**. Normative specification for post-GA breaking-point, saturation, and chaos
stress verification of **`arks`** (maintenance-mode verification expansion per
[[sot:root/autonomous-operation]] §11).

Whereas existing clean-room gates (`G0`–`G38`, `v1.0.0`–`v1.7.0`) prove functional correctness and
bounded soak stability under nominal concurrency, this specification intentionally pushes `arks`
**past capacity limits** inside resource-capped Docker containers to measure saturation curves,
backpressure behavior, and post-failure data integrity.

## 1. Breaking-point survival invariants (normative)

Under any overload or chaos scenario (`S1`–`S6`), `arks` MUST satisfy three survival invariants:

1. **Bounded degradation (fail-closed, never panic/OOM-storm):**
   - Exceeding `ARKS_HTTP_MAX_CONCURRENCY` MUST return HTTP `503` with `Retry-After: 1` without
     spawning unbounded worker threads.
   - Exceeding `ARKS_HTTP_MAX_BODY_BYTES` or sending decompression bombs MUST return HTTP `413`
     without exhausting memory.
   - Lock contention on `.git` or `ForgeStore` MUST either serialize cleanly or fail closed with
     an explicit error — never corrupt files or silently drop accepted writes.
2. **Zero post-storm corruption:**
   - Stock `git fsck --full --strict` on every touched repository after storm/crash recovery MUST
     exit `0` with zero missing, corrupt, or dangling-error objects.
   - Every HTTP `2xx`/`303` accepted write (issues, comments, releases, pushed refs, LFS objects)
     MUST persist with **zero lost updates** (`accepted == persisted`).
   - Zero orphan `.tmp` or `.lock` files MAY remain once writers stop (excluding intentional
     mid-crash state that is explicitly verified non-corrupting).
3. **Post-storm recovery:**
   - After overload traffic ceases and idle keep-alive windows elapse (`> KEEP_ALIVE_IDLE_SECS`),
     `/healthz` MUST respond HTTP `200`, and open file descriptor drift MUST stay bounded
     (`fd_delta <= 4`, target `0`).

## 2. Six-scenario stress catalog

| ID | Scenario | Implementation Phase | Stress Profile |
|----|----------|----------------------|----------------|
| **S1** | Multi-agent local `.git` contention storm (3-way: stock `git` shared vs `arks` shared vs `arks` coordinated worktrees + ref-shards + `arks lease`) | **Phase 1–2 (active)** | Step-up concurrent worker processes (`16–32` quick; `25–100` overload) |
| **S2** | `arks serve` connection saturation (`2.5×–3×` cap), Slowloris dribble, and oversized/gzip-bomb payload storm | **Phase 1–2 (active)** | `160–320` concurrent HTTP clients + `24–48` Slowloris + `8–16` `413` bombs |
| **S3** | All-in-one Forge mixed write storm (`ForgeStoreTx` + Smart-HTTP `push` + LFS `PUT`/`GET` + in-process SSH + concurrent readers) | **Phase 1–2 (active)** | `90–180` heterogeneous Forge writers + `16–32` pushes + `16–32` LFS + `12–24` SSH + `64–128` readers |
| **S4** | Large monorepo & pack/`xdiff` memory/CPU cap stress | Phase 3 (planned) | `10,000+` files/commits under strict Docker `--memory=512m/1g` |
| **S5** | Chaos & failure injection (`SIGKILL`, `ENOSPC` full-disk tmpfs, low `RLIMIT_NOFILE=128`, live `SIGHUP` reload storm) | **Phase 1–2 (active)** | Mid-write crash + `16MiB` tmpfs exhaustion + FD cap + repeated `SIGHUP` |
| **S6** | Long-running endurance soak (30m–2h+ RSS/FD/p99 drift) | Phase 3 (planned) | Sustained mixed workload with 10s telemetry sampling |

## 3. Venue isolation and receipt schema (`arks-stress-receipt/v1`)

1. **Docker cgroup isolation:** Official stress runs execute via
   `verify/stress/run-stress-docker.sh` inside a cgroup-capped container (`--cpus`, `--memory`,
   `--memory-swap`, `--ulimit nofile`, dedicated `16m` `--tmpfs` for `S5b ENOSPC`).
2. **Artifacts:** Every run writes three outputs under `verify/out/stress-<profile>/` (gitignored;
   promote curated receipts to `.spec/evidence/` only with full container specs):
   - `receipt.json` (`schema: "arks-stress-receipt/v1"`)
   - `telemetry.csv` (1-second `RSS`, `open_fds`, `threads`, active connections)
   - `report.md` (human-readable breaking-point & bottleneck summary)
3. **Honesty boundary:** Stress receipts report observed behavior under the exact recorded CPU,
   RAM, FD, and software versions (`arks --version`, `git --version`). They NEVER replace clean-room
   compatibility gates ([[sot:root/product-verification-clean-room]]) and MUST NOT be turned into
   blanket "faster than Git" claims ([[sot:root/public-surface]]).

## 4. Verification

1. `python3 -m py_compile verify/stress/stress_runner.py` and `bash -n verify/stress/run-stress-docker.sh`
   pass cleanly.
2. Executing `bash verify/stress/run-stress-docker.sh --profile overload` against the released
   `arks` binary completes all Phase 1–2 scenarios (`S1`, `S2`, `S3`, `S5`), emits a valid
   `arks-stress-receipt/v1` JSON receipt, and honestly reports both PASS invariants and any
   discovered bottlenecks or failure modes for Phase 4 tuning.
