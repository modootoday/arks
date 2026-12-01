# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T18:17:40Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `3eba0249`
- **arks:** `arks version 1.3.5`
- **Oracle stock git:** `git version 2.56.1`
- **Commands recorded:** `384` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/21`
- **Friction counts:** `P0=0`, `P1=0`, `P2=0`, `P3=1`

## Suite Summary

| Suite | Passed | Total | Status |
|-------|--------|-------|--------|
| `R1` | 8 | 8 | **PASS** |
| `R2` | 18 | 18 | **PASS** |
| `R3` | 19 | 19 | **PASS** |
| `R4` | 12 | 12 | **PASS** |
| `R5` | 12 | 12 | **PASS** |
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
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796149083626 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 25.53 | 24.26 | 1.05x | 29924 | 29924 |
| `diff HEAD~5..HEAD --stat` | 28.83 | 16.09 | 1.79x | 29924 | 29924 |
| `log -n 50 --oneline` | 7.28 | 8.0 | 0.91x | 29924 | 29924 |
| `grep -n RefUpdateGate` | 60.4 | 44.38 | 1.36x | 29924 | 29924 |
| `blame Cargo.toml` | 11.61 | 13.74 | 0.84x | 30180 | 30180 |
| `rev-list --count HEAD` | 9.5 | 9.5 | 1.0x | 30180 | 30180 |
| `diff-tree -r HEAD` | 4.94 | 7.32 | 0.67x | 30180 | 30180 |
| `show origin/main:.github/release-lines.json` | 7.14 | 5.17 | 1.38x | 30180 | 30180 |
