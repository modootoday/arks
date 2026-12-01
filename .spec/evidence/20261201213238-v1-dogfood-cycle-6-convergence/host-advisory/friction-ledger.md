# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T21:34:44Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `c02a03f3`
- **arks:** `arks version 1.3.6`
- **Oracle stock git:** `git version 2.56.1`
- **Commands recorded:** `490` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/26`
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
| `R16` | 15 | 15 | **PASS** |
| `R17` | 12 | 12 | **PASS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796160909307 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 27.55 | 29.62 | 0.93x | 32736 | 32736 |
| `diff HEAD~5..HEAD --stat` | 24.0 | 24.0 | 1.0x | 32736 | 32736 |
| `log -n 50 --oneline` | 7.33 | 7.3 | 1.0x | 32736 | 32736 |
| `grep -n RefUpdateGate` | 50.48 | 68.01 | 0.74x | 32736 | 32736 |
| `blame Cargo.toml` | 12.0 | 16.07 | 0.75x | 32736 | 32736 |
| `rev-list --count HEAD` | 12.0 | 12.0 | 1.0x | 32736 | 32736 |
| `diff-tree -r HEAD` | 5.53 | 7.45 | 0.74x | 32736 | 32736 |
| `show origin/main:.github/release-lines.json` | 7.21 | 5.34 | 1.35x | 32736 | 32736 |
