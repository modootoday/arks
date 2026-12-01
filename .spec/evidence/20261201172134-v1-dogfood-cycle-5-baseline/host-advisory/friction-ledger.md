# v1.0 Dogfooding Friction Ledger (baseline)

- **Generated:** `2026-12-01T17:23:33Z`
- **Venue:** `host-advisory` (advisory host)
- **Repository HEAD:** `39f54bca`
- **arks:** `arks version 1.3.5`
- **Oracle stock git:** `git version 2.56.1`
- **Commands recorded:** `384` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/21`
- **Friction counts:** `P0=1`, `P1=8`, `P2=0`, `P3=1`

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
| `R14` | 13 | 15 | **FINDINGS** |
| `R15` | 12 | 17 | **FINDINGS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R14-002` | **P0** | `R14` | `D2` | `arks` | R14 cross-worktree lease grant from wt1 bypassed wt0 active lease | granted lane:r14:hotfile	holder=agent-wt1	expires_at_ms=1796145869059 note: lease ≠ skip Git locks — still acquire ref/index *.lock on Git-compat writes  |
| `F-R14-003` | **P1** | `R14` | `D2` | `arks` | R14 lease inspect --json from wt2 did not see wt0 lease | []  |
| `F-R15-004` | **P1** | `R15` | `D2` | `git` | R15 commit symlink | expected exit 0, got 1 |
| `F-R15-005` | **P1** | `R15` | `D2` | `git` | R15 add/commit did not record symlink as 120000 tree entry | ls-tree='' |
| `F-R15-006` | **P1** | `R15` | `D2` | `git` | R15 restore dereferenced or failed to restore symlink target | is_symlink=True |
| `F-R15-007` | **P1** | `R15` | `D1` | `git` | R15 status detects worktree filemode diff (0755 vs 100644) | oracle mismatch (arks rc=0 vs git rc=0; arks_out='' vs oracle_out='M run.sh') |
| `F-R15-008` | **P1** | `R15` | `D1` | `git` | R15 clean status after gitattributes commit | oracle mismatch (arks rc=0 vs git rc=0; arks_out='?? link_to_readme' vs oracle_out='M sample.lf\n M sample.win\n?? link_to_readme') |
| `F-R15-009` | **P1** | `R15` | `D2` | `git` | R15 .gitattributes checkin normalization or binary preservation mismatch | lf_blob=b'lf1\r\nlf2\r\n' win_blob=b'win1\r\nwin2\r\n' bin_exact=True status='?? link_to_readme\n' |
| `F-R15-010` | **P1** | `R15` | `D2` | `git` | R15 checkout -- did not apply .gitattributes eol=crlf/eol=lf/binary | win_out=b'win1\r\nwin2\r\n' lf_out=b'lf1\r\nlf2\r\n' bin_exact=True |
| `F-R6-001` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796145836833 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 29.37 | 26.06 | 1.13x | 29924 | 29924 |
| `diff HEAD~5..HEAD --stat` | 24.51 | 16.18 | 1.51x | 29924 | 29924 |
| `log -n 50 --oneline` | 7.39 | 7.45 | 0.99x | 29924 | 29924 |
| `grep -n RefUpdateGate` | 49.46 | 40.6 | 1.22x | 29924 | 29924 |
| `blame Cargo.toml` | 11.71 | 11.74 | 1.0x | 30180 | 30180 |
| `rev-list --count HEAD` | 9.47 | 9.46 | 1.0x | 30180 | 30180 |
| `diff-tree -r HEAD` | 4.96 | 5.28 | 0.94x | 30180 | 30180 |
| `show origin/main:.github/release-lines.json` | 7.16 | 5.22 | 1.37x | 30180 | 30180 |
