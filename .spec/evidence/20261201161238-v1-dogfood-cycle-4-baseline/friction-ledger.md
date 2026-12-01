# v1.0 Dogfooding Friction Ledger (baseline)

- **Generated:** `2026-12-01T16:13:27Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `87d5db83`
- **arks:** `arks version 1.3.4`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `297` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/19`
- **Friction counts:** `P0=0`, `P1=1`, `P2=0`, `P3=1`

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
| `R12` | 15 | 16 | **FINDINGS** |
| `R13` | 16 | 16 | **PASS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R12-002` | **P1** | `R12` | `D1` | `git` | R12 log --show-signature omitted signature verification status | commit eb56858efce78fde1cb4b10f36715446e5647a55 author: dogfood signer <r12@example.invalid> date:   tue dec 1 16:13:25 2026 +0000      feat(r12): ssh signed commit   |
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796141638814 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 26.43 | 25.63 | 1.03x | 31120 | 31120 |
| `diff HEAD~5..HEAD --stat` | 26.8 | 15.92 | 1.68x | 31120 | 31120 |
| `log -n 50 --oneline` | 7.04 | 4.93 | 1.43x | 31120 | 31120 |
| `grep -n RefUpdateGate` | 62.48 | 40.96 | 1.53x | 31120 | 31120 |
| `blame Cargo.toml` | 11.31 | 11.32 | 1.0x | 31120 | 31120 |
| `rev-list --count HEAD` | 9.17 | 9.26 | 0.99x | 31120 | 31120 |
| `diff-tree -r HEAD` | 5.08 | 4.94 | 1.03x | 31120 | 31120 |
| `show origin/main:.github/release-lines.json` | 4.97 | 5.01 | 0.99x | 31120 | 31120 |
