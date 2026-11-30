---
id: sot:root/stress-overload-verification
title: Overload-inevitable stress, backpressure, and chaos verification (S1–S6)
status: active
created: 2026-11-29T15:00:00Z
updated: 2026-11-29T16:05:00Z
tags: [stress, overload, chaos, backpressure, concurrency, monorepo, soak, docker, verification, resilience]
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
    - .spec/plan/20261129160000-stress-zero-findings-goal-directive.plan.md
    - verify/stress/Dockerfile
    - verify/stress/stress_runner.py
    - verify/stress/run-stress-docker.sh
    - verify/stress/promote-receipt.py
    - docs/resilience.md
---

# Overload-inevitable stress, backpressure, and chaos verification (S1–S6)

Version **0.3.0**. Normative specification for post-GA breaking-point, saturation, monorepo,
endurance-soak, and chaos stress verification of **`arks`** (maintenance-mode verification
expansion per [[sot:root/autonomous-operation]] §11).

Whereas existing clean-room gates (`G0`–`G38`, `v1.0.0`–`v1.7.0`) prove functional correctness and
bounded soak stability under nominal concurrency, this specification intentionally pushes `arks`
**past capacity limits** inside resource-capped Docker containers to measure saturation curves,
backpressure behavior, large-tree memory ceilings, long-soak resource stability, and post-failure
data integrity.

## 1. Breaking-point survival invariants (normative)

Under any overload or chaos scenario (`S1`–`S6`), `arks` MUST satisfy three survival invariants:

1. **Bounded degradation (fail-closed, never panic/OOM-storm):**
   - Exceeding `ARKS_HTTP_MAX_CONCURRENCY` MUST return HTTP `503` with `Retry-After: 1` without
     spawning unbounded worker threads.
   - Exceeding `ARKS_HTTP_MAX_BODY_BYTES` or sending decompression bombs MUST return HTTP `413`
     without exhausting memory.
   - Transient `accept()` OS errors (`EMFILE`/`ENFILE`/`ECONNABORTED`/`EINTR`) or thread-spawn
     exhaustion MUST degrade gracefully (brief backoff or `503` fail-closed) without aborting the
     HTTP listener process.
   - Slowloris partial-header dribbles MUST be bounded by a cumulative header-read deadline so
     malicious slow clients cannot pin worker slots indefinitely.
   - Large-repository operations (`10,000` files + 4,000-line `xdiff` + `repack` + `clone`) MUST
     complete within cgroup memory caps (`< 512 MiB` peak child RSS) without OOM kills or crashes.
   - Lock contention on `.git` or `ForgeStore` MUST either serialize cleanly or fail closed with
     an explicit error — never corrupt files or silently drop accepted writes.
2. **Zero post-storm corruption:**
   - Stock `git fsck --full --strict` on every touched repository after storm/crash recovery MUST
     exit `0` with zero missing, corrupt, or dangling-error objects.
   - Every HTTP `2xx`/`303` accepted write (issues, comments, releases, pushed refs, LFS objects)
     MUST persist with **zero lost updates** (`accepted == persisted`).
   - Zero orphan `.tmp` or `.lock` files MAY remain once writers stop (and crash-leftover dead-PID
     `.store.json.*.tmp` files MUST be swept automatically on server startup).
3. **Post-storm & endurance recovery:**
   - After overload traffic or multi-minute endurance soak ceases and idle keep-alive windows elapse
     (`> KEEP_ALIVE_IDLE_SECS`), `/healthz` MUST respond HTTP `200`, open file descriptor drift MUST
     stay bounded (`fd_delta <= 4`, target `0`), and post-warmup RSS plateau growth MUST stay
     bounded (`<= 64 MiB`).

## 2. Six-scenario stress catalog

| ID | Scenario | Implementation Phase | Stress Profile |
|----|----------|----------------------|----------------|
| **S1** | Multi-agent local `.git` contention storm (3-way: stock `git` shared vs `arks` shared vs `arks` coordinated worktrees + ref-shards + `arks lease`) | **Phase 1–2 (active)** | Step-up concurrent worker processes (`16–32` quick; `25–100` overload) |
| **S2** | `arks serve` connection saturation (`2.5×–5×` cap), Slowloris dribble (`408` cutoff), and oversized/gzip-bomb payload storm | **Phase 1–2 (active)** | `128–256` barrier-synchronized HTTP clients + `24–48` Slowloris + `8–16` `413` bombs |
| **S3** | All-in-one Forge mixed write storm (`ForgeStoreTx` + Smart-HTTP `push` + LFS `PUT`/`GET` + in-process SSH + concurrent readers) | **Phase 1–2 (active)** | `90–180` heterogeneous Forge writers + `12–24` pushes + `12–24` LFS + `8–16` SSH + `48–96` readers |
| **S4** | Large monorepo & pack/`xdiff` memory/CPU cap stress (`add`/`commit`/`status`/`diff`/`repack`/`clone` side-by-side vs stock `git`) | **Phase 3 (active)** | `2,500` files (quick) / `10,000` files + 4,000-line `xdiff` + `2 MiB` binary (overload) under strict Docker memory cap (`< 512 MiB` peak RSS) |
| **S5** | Chaos & failure injection (`SIGKILL`, `ENOSPC` full-disk tmpfs, low `RLIMIT_NOFILE=128`, live `SIGHUP` reload storm) | **Phase 1–2 (active)** | Mid-write crash + `16MiB` tmpfs exhaustion + FD cap + repeated `SIGHUP` |
| **S6** | Long-running endurance soak (RSS/FD/p95 drift & leak audit under sustained mixed HTTP/Forge/Push/LFS/SSH + periodic `SIGHUP`) | **Phase 3 (active)** | `--soak-minutes` (`1`m quick, `5`m overload, `30`m endurance) with 10s telemetry sampling |

## 3. Venue isolation, receipt schema (`arks-stress-receipt/v1`), and public surface sync

1. **Docker cgroup isolation:** Official stress runs execute via
   `verify/stress/run-stress-docker.sh` inside a cgroup-capped container (`--cpus`, `--memory`,
   `--memory-swap`, `--ulimit nofile`, dedicated `16m` `--tmpfs` for `S5b ENOSPC`).
2. **Local artifacts:** Every run writes three outputs under `verify/out/stress-<profile>/`
   (gitignored):
   - `receipt.json` (`schema: "arks-stress-receipt/v1"`)
   - `telemetry.csv` (sub-second/10-second `RSS`, `open_fds`, `threads`)
   - `report.md` (human-readable breaking-point & bottleneck summary)
3. **Curated evidence promotion & public chart generation:**
   - Maintainers promote official Docker stress runs into `.spec/evidence/<ts>-<slug>/` via
     `python3 verify/stress/promote-receipt.py`, which stores `receipt.json`, `telemetry.csv`,
     `report.md`, and a structured `findings.json` ledger, and deterministically regenerates public
     chart data (`docs/_data/charts/stress-*.yml`) from `receipt.json`.
   - The public narrative in `docs/resilience.md` (plus cross-links in `README.md`,
     `docs/concurrent-sessions.md`, `docs/operations.md`, and `docs/performance.md`) MUST use plain
     human vocabulary (no internal Specfold gate jargon per [[sot:root/public-surface]]), cite the
     exact `.spec/evidence/` receipt and container limits, and report any open findings honestly
     until fixed and re-verified.
4. **Honesty boundary:** Stress receipts report observed behavior under the exact recorded CPU,
   RAM, FD, and software versions (`arks --version`, `git --version`). They NEVER replace clean-room
   compatibility gates ([[sot:root/product-verification-clean-room]]) and MUST NOT be turned into
   blanket "faster than Git" claims ([[sot:root/public-surface]]).

## 4. Zero-findings iterative hardening loop

To drive stress and chaos discoveries down to **zero open findings**, iterative maintenance waves
MUST follow [[plan:root/20261129160000]]:

1. Classify every discovered failure or degradation by severity (`P0` crash/corruption/lost-update,
   `P1` DoS/starvation/unbounded resource hold, `P2` burst/concurrency race, `P3` post-crash hygiene
   or tail-latency tuning).
2. Fix findings in priority order without ever weakening survival invariants, verify with targeted
   unit/E2E tests and a fresh cgroup-capped Docker overload run against the newly built binary, and
   promote the new receipt + refreshed public charts/docs on every convergence pass.
3. Exit only when `open_findings == 0` across all active scenarios (`S1`–`S6`), all survival
   invariants PASS in Docker, and `public-surface-drift-check.py --strict` is clean.

## 5. Verification

1. `python3 -m py_compile verify/stress/stress_runner.py verify/stress/promote-receipt.py` and
   `bash -n verify/stress/run-stress-docker.sh` pass cleanly.
2. Executing `bash verify/stress/run-stress-docker.sh --profile overload` against the target `arks`
   binary completes all active scenarios (`S1`–`S6`), emits a valid `arks-stress-receipt/v1` JSON
   receipt, and honestly reports both PASS invariants and any discovered findings.
3. Curated evidence under `.spec/evidence/` and public charts/pages under `docs/` pass
   `python3 verify/scripts/public-surface-drift-check.py --strict`.
