# v1.0 Dogfooding Friction Ledger (convergence)

- **Generated:** `2026-12-02T13:59:36Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `e6aeb2cd`
- **arks:** `arks version 1.3.7`
- **Oracle stock git:** `git version 2.55.0.windows.4`
- **Commands recorded:** `489` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/26`
- **Friction counts:** `P0=0`, `P1=0`, `P2=0`, `P3=2`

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
| `R15` | 16 | 16 | **PASS** |
| `R16` | 15 | 15 | **PASS** |
| `R17` | 12 | 12 | **PASS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796219930950 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |
| `F-R7-002` | **P3** | `R7` | `D1` | `git` | R7 latency hotspot: status --porcelain (1.78x stock git) | arks=130.02ms vs git=73.02ms (ratio=1.78x, rss=NonekB) |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 130.02 | 73.02 | 1.78x | n/a | n/a |
| `diff HEAD~5..HEAD --stat` | 31.79 | 65.08 | 0.49x | n/a | n/a |
| `log -n 50 --oneline` | 20.56 | 43.37 | 0.47x | n/a | n/a |
| `grep -n RefUpdateGate` | 167.9 | 303.98 | 0.55x | n/a | n/a |
| `blame Cargo.toml` | 15.33 | 50.59 | 0.3x | n/a | n/a |
| `rev-list --count HEAD` | 17.1 | 39.01 | 0.44x | n/a | n/a |
| `diff-tree -r HEAD` | 10.32 | 35.54 | 0.29x | n/a | n/a |
| `show origin/main:.github/release-lines.json` | 12.92 | 34.97 | 0.37x | n/a | n/a |
