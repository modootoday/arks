# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T15:12:30Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `e09ac66a`
- **arks:** `arks version 1.3.3`
- **Oracle stock git:** `git version 2.56.1`
- **Commands recorded:** `236` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/13`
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

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796137985452 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 32.21 | 96.97 | 0.33x | 25448 | 25448 |
| `diff HEAD~5..HEAD --stat` | 20.24 | 11.72 | 1.73x | 25448 | 25448 |
| `log -n 50 --oneline` | 8.0 | 8.0 | 1.0x | 25448 | 25448 |
| `grep -n RefUpdateGate` | 48.0 | 48.0 | 1.0x | 25448 | 25448 |
| `blame Cargo.toml` | 11.56 | 16.07 | 0.72x | 25448 | 25448 |
| `rev-list --count HEAD` | 9.51 | 9.65 | 0.99x | 25448 | 25448 |
| `diff-tree -r HEAD` | 7.18 | 7.45 | 0.96x | 25448 | 25448 |
| `show origin/main:.github/release-lines.json` | 7.33 | 5.32 | 1.38x | 25448 | 25448 |
