# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-01T12:47:45Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `bd73c114`
- **arks:** `arks version 1.3.2`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `166` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/7`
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

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796129302279 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 27.71 | 37.22 | 0.74x | 27236 | 27236 |
| `diff HEAD~5..HEAD --stat` | 22.12 | 13.7 | 1.61x | 27236 | 27236 |
| `log -n 50 --oneline` | 7.05 | 4.92 | 1.43x | 27236 | 27236 |
| `grep -n RefUpdateGate` | 50.82 | 33.36 | 1.52x | 27236 | 27236 |
| `blame Cargo.toml` | 9.2 | 11.35 | 0.81x | 27236 | 27236 |
| `rev-list --count HEAD` | 9.11 | 7.11 | 1.28x | 27236 | 27236 |
| `diff-tree -r HEAD` | 4.93 | 4.88 | 1.01x | 27236 | 27236 |
| `show origin/main:.github/release-lines.json` | 4.87 | 4.95 | 0.98x | 27236 | 27236 |
