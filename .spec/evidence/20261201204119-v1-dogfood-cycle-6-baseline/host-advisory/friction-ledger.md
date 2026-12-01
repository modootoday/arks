# v1.0 Dogfooding Friction Ledger (baseline)

- **Generated:** `2026-12-01T20:44:34Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `cf1c4e30`
- **arks:** `arks version 1.3.6`
- **Oracle stock git:** `git version 2.56.1`
- **Commands recorded:** `490` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/26`
- **Friction counts:** `P0=0`, `P1=8`, `P2=0`, `P3=1`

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
| `R16` | 10 | 15 | **FINDINGS** |
| `R17` | 10 | 12 | **FINDINGS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R16-002` | **P1** | `R16` | `D1` | `git` | R16 config [includeIf gitdir:] match user.email | oracle mismatch (arks rc=0 vs git rc=0; arks_out='base@example.invalid' vs oracle_out='work-include@example.invalid') |
| `F-R16-003` | **P1** | `R16` | `D1` | `git` | R16 config [includeIf gitdir/i:] case-insensitive match | expected exit 0, got 1; oracle mismatch (arks rc=1 vs git rc=0; arks_out='' vs oracle_out='matched-upper') |
| `F-R16-004` | **P1** | `R16` | `D1` | `git` | R16 config [includeIf onbranch:feature/] active | expected exit 0, got 1; oracle mismatch (arks rc=1 vs git rc=0; arks_out='' vs oracle_out='feat-active') |
| `F-R16-005` | **P1** | `R16` | `D1` | `git` | R16 config --show-origin --show-scope on includeIf key | expected exit 0, got 1; oracle mismatch (arks rc=1 vs git rc=0; arks_out='' vs oracle_out='global\tfile:<tmp>/r16-home/inc-work.gitconfig\tacme-work') |
| `F-R16-006` | **P1** | `R16` | `D2` | `git` | R16 rebase -i --autosquash did not reorder/fold fixup! and squash! commits | subjects=['feat: alpha', 'feat: beta', 'fixup! feat: alpha', 'squash! feat: beta'] alpha='alpha-v2\n' beta='beta-v2\n' |
| `F-R16-007` | **P1** | `R16` | `D2` | `git` | R16 worktree remove refused when locked | expected exit 128, got 1 \| stderr: error: working tree '<tmp>/r16-wt-a' is locked; unlock before remove |
| `F-R17-008` | **P1** | `R17` | `D2` | `git` | R17 commit-msg pass | expected exit 0, got 1 \| stderr: grep: : No such file or directory missing [R17] error: hook commit-msg failed with 1 |
| `F-R17-009` | **P1** | `R17` | `D2` | `arks` | R17 arks migrate did not persist imported issues/PRs/releases or fail closed | store_exists=True bad_rc=1 keys=['issues', 'next_id', 'next_release_id', 'releases'] |
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796157901536 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 28.68 | 37.49 | 0.77x | 32736 | 32736 |
| `diff HEAD~5..HEAD --stat` | 33.02 | 16.03 | 2.06x | 32736 | 32736 |
| `log -n 50 --oneline` | 7.16 | 7.33 | 0.98x | 32736 | 32736 |
| `grep -n RefUpdateGate` | 66.96 | 42.51 | 1.58x | 32736 | 32736 |
| `blame Cargo.toml` | 11.58 | 13.85 | 0.84x | 32736 | 32736 |
| `rev-list --count HEAD` | 9.34 | 9.65 | 0.97x | 32736 | 32736 |
| `diff-tree -r HEAD` | 5.05 | 7.61 | 0.66x | 32736 | 32736 |
| `show origin/main:.github/release-lines.json` | 7.33 | 5.24 | 1.4x | 32736 | 32736 |
