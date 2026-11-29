---
id: plan:root/20261129160000
title: Zero-findings overload stress & hardening goal directive (S1–S6 iterative convergence)
status: completed
created: 2026-11-29T15:20:00Z
updated: 2026-11-29T16:50:00Z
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

## Completion ledger (Converged to `open_findings_count == 0` across `S1`–`S6`)

| Wave | Evidence folder | Scope | Survival PASS | Open findings | Summary |
|------|-----------------|-------|---------------|---------------|---------|
| Baseline | `.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/` | `S1,S2,S3,S5` | 3/4 | **4** (`F1` P0, `F2` P1, `F3` P2, `F4` P3) | Caught `RLIMIT_NOFILE=128` `EMFILE` exit, Slowloris slot pinning, burst-spawn race, and dead-PID `.store.json.*.tmp` leftovers |
| Wave 1 (PR `#240`) | `.spec/evidence/20261129154152-v1-2-0-wave1-f1-f4-hardened/` | `S1,S2,S3,S5` | 4/4 | **0** (Phase 1–2) | Resolved `F1`–`F4` with 4 regression tests; verified 48/48 Slowloris `408`, `EMFILE` backoff survival, atomic pre-spawn cap, `orphan_tmps=0` |
| Wave 2 (PR `#243`) | `.spec/evidence/20261129162421-v1-2-0-wave2-s1-s6-baseline/` | `S1`–`S6` (`--memory=512m`) | 6/6 | **2** (`F5` P2, `F6` P2) | Added `S4` (10,002-file monorepo) and `S6` (5m endurance soak); surfaced 10k `status`/`diff` stat-cache miss (`F5`) and `handle_unified_api` unconditional `lock_mut` + `ForgeStore` deep-clone (`F6`) |
| Wave 3 (Final) | `.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/` | `S1`–`S6` (`--memory=512m`) | **6/6** | **0** (`P0=0,P1=0,P2=0,P3=0`) | Resolved `F5` (`diff_stat` `216.4ms -> 53.7ms` / `0.91x` Git, `diff_full` `238.0ms -> 68.9ms` / `0.77x` Git, `status` `2.0x` faster) and `F6` (`S6` `rss_growth = 0.0 kB`, `p95: 1.52ms -> 1.18ms`, `fd_delta = 0`, 46,898 HTTP 200, 0 lost updates) |

All exit criteria (`overall_pass == true`, `open_findings_count == 0`, `git fsck --full --strict` exit 0 across every touched repo, `fd_delta == 0`, `0` orphan `.lock`/`.tmp`, strict public surface drift check 0 errors / 0 warnings) are satisfied.

