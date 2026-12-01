# v1.0 Dogfooding Friction Ledger (baseline)

- **Generated:** `2026-12-01T12:17:36Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `e19c2ab5`
- **arks:** `arks version 1.3.2`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `166` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/7`
- **Friction counts:** `P0=0`, `P1=4`, `P2=0`, `P3=1`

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
| `R9` | 13 | 17 | **FINDINGS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R9-002` | **P1** | `R9` | `D2` | `git` | R9 bundle create | expected exit 0, got 1 \| stderr: error: store: object not found: 11fad0cb4d78518333cdc5e0d36f4f4da8be7abe |
| `F-R9-003` | **P1** | `R9` | `D1` | `git` | R9 bundle verify (arks) | expected exit 0, got 1 \| stderr: error: could not open '<tmp>/r9-pack-a.bundle' |
| `F-R9-004` | **P1** | `R9` | `D2` | `git` | R9 bundle unbundle | expected exit 0, got 1 \| stderr: error: could not open '<tmp>/r9-pack-a.bundle' |
| `F-R9-005` | **P1** | `R9` | `D1` | `git` | R9 log --follow --oneline across rename | oracle mismatch (arks rc=0 vs git rc=0; arks_out='c594d46 fix(r9): edit rename_moved\n5bc9aeb refactor(r9): rename to rename_moved' vs oracle_out='c594d46 fix(r9): edit rename_moved\n5bc9aeb refactor(r9): rename to rename_moved\n83bd837 feat(r9): add rename_orig') |
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796127492927 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 28.6 | 23.56 | 1.21x | 27476 | 27476 |
| `diff HEAD~5..HEAD --stat` | 23.26 | 12.0 | 1.94x | 27476 | 27476 |
| `log -n 50 --oneline` | 7.11 | 4.95 | 1.44x | 27476 | 27476 |
| `grep -n RefUpdateGate` | 42.92 | 39.12 | 1.1x | 27476 | 27476 |
| `blame Cargo.toml` | 11.47 | 11.85 | 0.97x | 27476 | 27476 |
| `rev-list --count HEAD` | 9.31 | 9.34 | 1.0x | 27476 | 27476 |
| `diff-tree -r HEAD` | 5.03 | 4.89 | 1.03x | 27476 | 27476 |
| `show origin/main:.github/release-lines.json` | 4.9 | 4.95 | 0.99x | 27476 | 27476 |
