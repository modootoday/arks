# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T09:36:42Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `de0e5aa4`
- **arks:** `arks version 1.3.1`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `93` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/4`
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

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796117859277 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 27.16 | 48.0 | 0.57x | 25472 | 25472 |
| `diff HEAD~5..HEAD --stat` | 27.29 | 21.23 | 1.29x | 25472 | 25472 |
| `log -n 50 --oneline` | 7.2 | 4.99 | 1.44x | 25472 | 25472 |
| `grep -n RefUpdateGate` | 60.97 | 39.2 | 1.56x | 25472 | 25472 |
| `blame Cargo.toml` | 11.53 | 11.58 | 1.0x | 25472 | 25472 |
| `rev-list --count HEAD` | 9.54 | 9.54 | 1.0x | 25472 | 25472 |
| `diff-tree -r HEAD` | 5.07 | 5.05 | 1.0x | 25472 | 25472 |
| `show origin/main:.github/release-lines.json` | 4.98 | 5.24 | 0.95x | 25472 | 25472 |
