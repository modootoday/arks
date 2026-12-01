# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T18:16:38Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `3eba0249`
- **arks:** `arks version 1.3.5`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `383` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/21`
- **Friction counts:** `P0=0`, `P1=0`, `P2=0`, `P3=2`

## Suite Summary

| Suite | Passed | Total | Status |
|-------|--------|-------|--------|
| `R1` | 8 | 8 | **PASS** |
| `R2` | 18 | 18 | **PASS** |
| `R3` | 19 | 19 | **PASS** |
| `R4` | 12 | 12 | **PASS** |
| `R5` | 11 | 11 | **PASS** |
| `R6` | 12 | 13 | **FINDINGS** |
| `R7` | 8 | 8 | **PASS** |
| `R8` | 15 | 15 | **PASS** |
| `R9` | 17 | 17 | **PASS** |
| `R10` | 17 | 17 | **PASS** |
| `R11` | 16 | 16 | **PASS** |
| `R12` | 16 | 16 | **PASS** |
| `R13` | 16 | 16 | **PASS** |
| `R14` | 15 | 15 | **PASS** |
| `R15` | 17 | 17 | **PASS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796149022417 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |
| `F-R7-002` | **P3** | `R7` | `D1` | `git` | R7 latency hotspot: grep -n RefUpdateGate (1.64x stock git) | arks=66.96ms vs git=40.79ms (ratio=1.64x, rss=33472kB) |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 26.45 | 27.16 | 0.97x | 33472 | 33472 |
| `diff HEAD~5..HEAD --stat` | 28.85 | 17.87 | 1.61x | 33472 | 33472 |
| `log -n 50 --oneline` | 7.01 | 4.94 | 1.42x | 33472 | 33472 |
| `grep -n RefUpdateGate` | 66.96 | 40.79 | 1.64x | 33472 | 33472 |
| `blame Cargo.toml` | 11.32 | 11.43 | 0.99x | 33472 | 33472 |
| `rev-list --count HEAD` | 9.28 | 9.29 | 1.0x | 33472 | 33472 |
| `diff-tree -r HEAD` | 5.49 | 4.96 | 1.11x | 33728 | 33728 |
| `show origin/main:.github/release-lines.json` | 5.62 | 5.06 | 1.11x | 33728 | 33728 |
