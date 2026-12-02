# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-02T13:56:21Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `e6aeb2cd`
- **arks:** `arks version 1.3.7`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `489` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/26`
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
| `R14` | 15 | 15 | **PASS** |
| `R15` | 17 | 17 | **PASS** |
| `R16` | 15 | 15 | **PASS** |
| `R17` | 12 | 12 | **PASS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796219797892 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 11.0 | 110.42 | 0.1x | 36220 | 36220 |
| `diff HEAD~5..HEAD --stat` | 13.07 | 17.48 | 0.75x | 36220 | 36220 |
| `log -n 50 --oneline` | 4.7 | 4.78 | 0.98x | 36220 | 36220 |
| `grep -n RefUpdateGate` | 8.8 | 21.74 | 0.4x | 36220 | 36220 |
| `blame Cargo.toml` | 13.12 | 8.98 | 1.46x | 36220 | 36220 |
| `rev-list --count HEAD` | 4.65 | 4.61 | 1.01x | 36220 | 36220 |
| `diff-tree -r HEAD` | 2.56 | 2.54 | 1.01x | 36220 | 36220 |
| `show origin/main:.github/release-lines.json` | 2.46 | 2.58 | 0.95x | 36220 | 36220 |
