# v1.0 Dogfooding Friction Ledger (baseline)

- **Generated:** `2026-12-01T16:14:18Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `87d5db83`
- **arks:** `arks version 1.3.4`
- **Oracle stock git:** `git version 2.56.1`
- **Commands recorded:** `298` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/19`
- **Friction counts:** `P0=0`, `P1=1`, `P2=0`, `P3=1`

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
| `R12` | 15 | 16 | **FINDINGS** |
| `R13` | 16 | 16 | **PASS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R12-002` | **P1** | `R12` | `D1` | `git` | R12 log --show-signature omitted signature verification status | commit 959f5716d67f235182d881b5e8dc11e2d85404d4 author: dogfood signer <r12@example.invalid> date:   tue dec 1 16:14:16 2026 +0000      feat(r12): ssh signed commit   |
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796141690602 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 21.64 | 139.94 | 0.15x | 27528 | 27528 |
| `diff HEAD~5..HEAD --stat` | 26.66 | 16.38 | 1.63x | 27528 | 27528 |
| `log -n 50 --oneline` | 7.29 | 7.3 | 1.0x | 27528 | 27528 |
| `grep -n RefUpdateGate` | 59.39 | 43.81 | 1.36x | 27528 | 27528 |
| `blame Cargo.toml` | 12.0 | 14.2 | 0.85x | 27528 | 27528 |
| `rev-list --count HEAD` | 9.61 | 8.54 | 1.13x | 27528 | 27528 |
| `diff-tree -r HEAD` | 5.63 | 4.3 | 1.31x | 27528 | 27528 |
| `show origin/main:.github/release-lines.json` | 5.65 | 4.28 | 1.32x | 27528 | 27528 |
