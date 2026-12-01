# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T09:37:21Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `de0e5aa4`
- **arks:** `arks version 1.3.1`
- **Oracle stock git:** `git version 2.56.1`
- **Commands recorded:** `94` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/4`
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

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796117898699 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 29.55 | 127.82 | 0.23x | 21760 | 21760 |
| `diff HEAD~5..HEAD --stat` | 24.83 | 18.42 | 1.35x | 21760 | 21760 |
| `log -n 50 --oneline` | 7.57 | 7.81 | 0.97x | 21760 | 21760 |
| `grep -n RefUpdateGate` | 53.57 | 39.26 | 1.36x | 21760 | 21760 |
| `blame Cargo.toml` | 11.63 | 11.98 | 0.97x | 21760 | 21760 |
| `rev-list --count HEAD` | 9.53 | 9.73 | 0.98x | 21760 | 21760 |
| `diff-tree -r HEAD` | 7.39 | 7.62 | 0.97x | 21760 | 21760 |
| `show origin/main:.github/release-lines.json` | 9.5 | 9.74 | 0.98x | 21760 | 21760 |
