# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T15:11:42Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `e09ac66a`
- **arks:** `arks version 1.3.3`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `235` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/13`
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

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796137936684 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 25.31 | 22.18 | 1.14x | 29256 | 29256 |
| `diff HEAD~5..HEAD --stat` | 17.74 | 11.35 | 1.56x | 29256 | 29256 |
| `log -n 50 --oneline` | 7.01 | 4.23 | 1.66x | 29256 | 29256 |
| `grep -n RefUpdateGate` | 46.15 | 44.48 | 1.04x | 29256 | 29256 |
| `blame Cargo.toml` | 11.32 | 11.37 | 1.0x | 29256 | 29256 |
| `rev-list --count HEAD` | 9.64 | 9.09 | 1.06x | 29256 | 29256 |
| `diff-tree -r HEAD` | 4.27 | 5.69 | 0.75x | 29256 | 29256 |
| `show origin/main:.github/release-lines.json` | 4.8 | 4.89 | 0.98x | 29256 | 29256 |
