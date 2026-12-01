# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T16:30:37Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `02a1760d`
- **arks:** `arks version 1.3.4`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `297` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/19`
- **Friction counts:** `P0=0`, `P1=0`, `P2=0`, `P3=1`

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

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796142668898 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 27.01 | 24.21 | 1.12x | 31228 | 31228 |
| `diff HEAD~5..HEAD --stat` | 26.66 | 13.66 | 1.95x | 31228 | 31228 |
| `log -n 50 --oneline` | 7.24 | 7.23 | 1.0x | 31228 | 31228 |
| `grep -n RefUpdateGate` | 53.25 | 42.45 | 1.25x | 31228 | 31228 |
| `blame Cargo.toml` | 11.66 | 14.58 | 0.8x | 31228 | 31228 |
| `rev-list --count HEAD` | 12.08 | 12.57 | 0.96x | 31228 | 31228 |
| `diff-tree -r HEAD` | 7.6 | 2.38 | 3.19x | 31228 | 31228 |
| `show origin/main:.github/release-lines.json` | 7.33 | 5.14 | 1.43x | 31228 | 31228 |
