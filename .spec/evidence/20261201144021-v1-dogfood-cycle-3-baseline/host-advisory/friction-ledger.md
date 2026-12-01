# v1.0 Dogfooding Friction Ledger (baseline)

- **Generated:** `2026-12-01T14:41:50Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `74ee3f2a`
- **arks:** `arks version 1.3.3`
- **Oracle stock git:** `git version 2.56.1`
- **Commands recorded:** `236` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/13`
- **Friction counts:** `P0=0`, `P1=3`, `P2=0`, `P3=1`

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
| `R10` | 14 | 17 | **FINDINGS** |
| `R11` | 16 | 16 | **PASS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R10-002` | **P1** | `R10` | `D2` | `git` | R10 sparse-checkout init --cone worktree mismatch | readme=True web=True core=True |
| `F-R10-003` | **P1** | `R10` | `D3` | `git` | R10 partial clone --filter=blob:none | expected exit 0, got 1 \| stderr: Cloning into '<tmp>/r10-partial-blob'... error: peer did not advertise filter; --filter partial-clone not claimed against this peer |
| `F-R10-004` | **P1** | `R10` | `D3` | `git` | R10 partial clone --filter=tree:0 | expected exit 0, got 1 \| stderr: Cloning into '<tmp>/r10-partial-tree'... error: peer did not advertise filter; --filter partial-clone not claimed against this peer |
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796136150093 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 31.42 | 26.34 | 1.19x | 25444 | 25444 |
| `diff HEAD~5..HEAD --stat` | 24.43 | 16.02 | 1.52x | 25444 | 25444 |
| `log -n 50 --oneline` | 7.22 | 7.43 | 0.97x | 25444 | 25444 |
| `grep -n RefUpdateGate` | 45.24 | 40.44 | 1.12x | 25444 | 25444 |
| `blame Cargo.toml` | 11.56 | 11.7 | 0.99x | 25444 | 25444 |
| `rev-list --count HEAD` | 9.34 | 9.51 | 0.98x | 25444 | 25444 |
| `diff-tree -r HEAD` | 5.12 | 7.31 | 0.7x | 25444 | 25444 |
| `show origin/main:.github/release-lines.json` | 7.18 | 5.2 | 1.38x | 25444 | 25444 |
