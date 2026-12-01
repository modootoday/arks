# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T16:31:28Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `02a1760d`
- **arks:** `arks version 1.3.4`
- **Oracle stock git:** `git version 2.56.1`
- **Commands recorded:** `298` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/19`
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

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796142720873 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 20.48 | 28.16 | 0.73x | 27400 | 27400 |
| `diff HEAD~5..HEAD --stat` | 24.31 | 14.13 | 1.72x | 27400 | 27400 |
| `log -n 50 --oneline` | 7.34 | 7.6 | 0.97x | 27400 | 27400 |
| `grep -n RefUpdateGate` | 47.78 | 39.08 | 1.22x | 27400 | 27400 |
| `blame Cargo.toml` | 11.41 | 13.89 | 0.82x | 27400 | 27400 |
| `rev-list --count HEAD` | 9.39 | 9.4 | 1.0x | 27400 | 27400 |
| `diff-tree -r HEAD` | 5.13 | 7.23 | 0.71x | 27400 | 27400 |
| `show origin/main:.github/release-lines.json` | 5.14 | 5.24 | 0.98x | 27400 | 27400 |
