# v1.0 Dogfooding Friction Ledger (baseline)

- **Generated:** `2026-12-01T14:41:08Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `74ee3f2a`
- **arks:** `arks version 1.3.3`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `235` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/13`
- **Friction counts:** `P0=0`, `P1=3`, `P2=0`, `P3=1`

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
| `R10` | 14 | 17 | **FINDINGS** |
| `R11` | 16 | 16 | **PASS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R10-002` | **P1** | `R10` | `D2` | `git` | R10 sparse-checkout init --cone worktree mismatch | readme=True web=True core=True |
| `F-R10-003` | **P1** | `R10` | `D3` | `git` | R10 partial clone --filter=blob:none | expected exit 0, got 1 \| stderr: Cloning into '<tmp>/r10-partial-blob'... error: peer did not advertise filter; --filter partial-clone not claimed against this peer |
| `F-R10-004` | **P1** | `R10` | `D3` | `git` | R10 partial clone --filter=tree:0 | expected exit 0, got 1 \| stderr: Cloning into '<tmp>/r10-partial-tree'... error: peer did not advertise filter; --filter partial-clone not claimed against this peer |
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796136101619 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 20.75 | 24.04 | 0.86x | 29228 | 29228 |
| `diff HEAD~5..HEAD --stat` | 24.36 | 15.92 | 1.53x | 29228 | 29228 |
| `log -n 50 --oneline` | 7.3 | 7.36 | 0.99x | 29228 | 29228 |
| `grep -n RefUpdateGate` | 51.72 | 42.2 | 1.23x | 29228 | 29228 |
| `blame Cargo.toml` | 11.48 | 11.54 | 0.99x | 29228 | 29228 |
| `rev-list --count HEAD` | 13.49 | 10.87 | 1.24x | 29228 | 29228 |
| `diff-tree -r HEAD` | 5.02 | 5.12 | 0.98x | 29228 | 29228 |
| `show origin/main:.github/release-lines.json` | 4.93 | 6.69 | 0.74x | 29228 | 29228 |
