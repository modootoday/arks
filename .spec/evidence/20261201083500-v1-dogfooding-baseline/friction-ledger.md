# v1.0 Dogfooding Friction Ledger (baseline)

- **Generated:** `2026-12-01T08:34:09Z`
- **Venue:** `docker-cleanroom` (authoritative clean-room)
- **Repository HEAD:** `ef15a5e9`
- **arks:** `arks version 1.3.1`
- **Oracle stock git:** `git version 2.43.0`
- **Commands recorded:** `94` (`fallback_used=0`)
- **Post-write `git fsck --full --strict` failures:** `0/4`
- **Friction counts:** `P0=0`, `P1=13`, `P2=6`, `P3=1`

## Suite Summary

| Suite | Passed | Total | Status |
|-------|--------|-------|--------|
| `R1` | 8 | 8 | **PASS** |
| `R2` | 14 | 18 | **FINDINGS** |
| `R3` | 15 | 19 | **FINDINGS** |
| `R4` | 9 | 12 | **FINDINGS** |
| `R5` | 7 | 11 | **FINDINGS** |
| `R6` | 10 | 13 | **FINDINGS** |
| `R7` | 6 | 8 | **FINDINGS** |

## Ranked Friction Findings

| ID | Severity | Suite | Level | Personality | Title | Detail |
|----|----------|-------|-------|-------------|-------|--------|
| `F-R2-001` | **P1** | `R2` | `D2` | `git` | R2 gate rev-list --merges | expected exit 0, got 1; oracle mismatch (arks rc=1 vs git rc=0; arks_out='' vs oracle_out='') \| stderr: error: store: object not found: 11fad0cb4d78518333cdc5e0d36f4f4da8be7abe |
| `F-R2-002` | **P1** | `R2` | `D2` | `git` | R2 gate rev-list origin/v1.0..HEAD | expected exit 0, got 1; oracle mismatch (arks rc=1 vs git rc=0; arks_out='' vs oracle_out='6e73ba763c158f3d2dcd30efbd742ea7881d8bb1') \| stderr: error: store: object not found: 11fad0cb4d78518333cdc5e0d36f4f4da8be7abe |
| `F-R2-003` | **P1** | `R2` | `D2` | `git` | R2 gate 3-dot diff --name-only origin/v1.0...HEAD | expected exit 0, got 1; oracle mismatch (arks rc=1 vs git rc=0; arks_out='' vs oracle_out='docs/dogfood-smoke.txt') \| stderr: error: store: object not found: 11fad0cb4d78518333cdc5e0d36f4f4da8be7abe |
| `F-R2-004` | **P1** | `R2` | `D4` | `git` | agy-governance-check.py gate failed under --vcs-bin arks | Traceback (most recent call last):   File "<repo>/verify/scripts/agy-governance-check.py", line 829, in <module>     raise SystemExit(main())                      ^^^^^^   File "<repo>/verify/scripts/agy-governance-check.py", line 825, in main     return args.func(args)            ^^^^^^^^^^^^^^^   File "<repo>/verify/scripts/agy-governance-check.py", line 556, in cmd_gate     merges = run(["git", "rev-list", "--merges", rev_range])              ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^   File " |
| `F-R3-005` | **P1** | `R3` | `D2` | `git` | R3 clean rebase v1.0 | expected exit 0, got 1 \| stderr: error: store: object not found: 11fad0cb4d78518333cdc5e0d36f4f4da8be7abe |
| `F-R3-006` | **P1** | `R3` | `D2` | `git` | R3 rebase --abort | expected exit 0, got 128 \| stderr: fatal: No rebase in progress? |
| `F-R3-007` | **P1** | `R3` | `D2` | `git` | R3 rebase --continue | expected exit 0, got 128 \| stderr: fatal: No rebase in progress? |
| `F-R3-008` | **P1** | `R3` | `D2` | `git` | R3 cherry-pick | expected exit 0, got 1 \| stderr: The previous cherry-pick is now empty, possibly due to conflict resolution. If you wish to commit it anyway, use:      git commit --allow-empty |
| `F-R4-009` | **P1** | `R4` | `D3` | `git` | R4 Smart HTTP fetch +refspec | expected exit 0, got 1 \| stderr: error: fetch <src>:<dst> refspec not claimed: +refs/heads/v1.0:refs/remotes/origin/v1.0 |
| `F-R5-014` | **P1** | `R5` | `D3` | `gh` | R5 governance run list --branch --json | expected exit 0, got 1 \| stderr: arks run list: Not Found (HTTP 404) |
| `F-R5-015` | **P1** | `R5` | `D4` | `gh` | agy-governance-check.py sweep failed under --vcs-bin/--forge-bin arks | Traceback (most recent call last):   File "<repo>/verify/scripts/agy-governance-check.py", line 829, in <module>     raise SystemExit(main())                      ^^^^^^   File "<repo>/verify/scripts/agy-governance-check.py", line 825, in main     return args.func(args)            ^^^^^^^^^^^^^^^   File "<repo>/verify/scripts/agy-governance-check.py", line 373, in cmd_sweep     runs = gh_json(            ^^^^^^^^   File "<repo>/verify/scripts/agy-governance-check.py", line 308, in gh_json     return jso |
| `F-R7-019` | **P1** | `R7` | `D1` | `git` | R7 workload exit mismatch: blame Cargo.toml | arks_rc=1, git_rc=0 |
| `F-R7-020` | **P1** | `R7` | `D1` | `git` | R7 workload exit mismatch: rev-list --count HEAD | arks_rc=1, git_rc=0 |
| `F-R4-010` | **P2** | `R4` | `D3` | `git` | R4 ls-remote via url.<base>.insteadOf | expected exit 0, got 128 \| stderr: fatal: 'arks-alias://r4-mirror.git' does not appear to be a git repository fatal: Could not read from remote repository.  Please make sure you have the correct access rights and the repository exists. |
| `F-R4-011` | **P2** | `R4` | `D3` | `git` | R4 ls-remote via -c http.extraHeader | expected exit 0, got 128 \| stderr: fatal: http: HTTP 401: unauthorized |
| `F-R5-012` | **P2** | `R5` | `D3` | `gh` | R5 gh auth via GH_TOKEN env var (no hub-token file) | expected exit 0, got 1 \| stderr: arks repo create: not logged in — arks auth login |
| `F-R5-013` | **P2** | `R5` | `D3` | `gh` | R5 pr list auto-detecting owner/repo from remote.origin.url | expected exit 0, got 1 \| stderr: arks pr list: set --repo owner/name, ARKS_HUB_REPO, or repo set-default |
| `F-R6-016` | **P2** | `R6` | `D1` | `arks` | R6 shim install --only git | expected exit 0, got 2 \| stderr: error: shim: unknown option '--only' |
| `F-R6-017` | **P2** | `R6` | `D1` | `arks` | doctor --json lacks shim/PATH/remote dogfooding readiness diagnostics | keys present: ['arks_version', 'binary', 'git_compat_version', 'personality', 'repository', 'ssh_agent', 'ssh_config', 'ssl_cainfo'] |
| `F-R6-018` | **P3** | `R6` | `D2` | `arks` | lease inspect leaks internal jargon (AGENT-004) | lane:v1.0:L-verify	holder=session-a	expires_at_ms=1796114106357 note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination) note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks) note: WT-00 |

## R7 Real-Repository Performance Profile (3-repeat median)

| Workload | arks (ms) | stock git (ms) | Ratio | arks RSS (kB) | git RSS (kB) |
|----------|-----------|----------------|-------|---------------|--------------|
| `status --porcelain` | 28.75 | 64.25 | 0.45x | 25628 | 25628 |
| `diff HEAD~5..HEAD --stat` | 35.58 | 23.03 | 1.54x | 25628 | 25628 |
| `log -n 50 --oneline` | 7.08 | 4.94 | 1.43x | 25628 | 25628 |
| `grep -n RefUpdateGate` | 52.49 | 42.37 | 1.24x | 25628 | 25628 |
| `blame Cargo.toml` | 9.48 | 11.61 | 0.82x | 25756 | 25756 |
| `rev-list --count HEAD` | 9.29 | 9.37 | 0.99x | 25756 | 25756 |
| `diff-tree -r HEAD` | 5.02 | 5.0 | 1.0x | 25756 | 25756 |
| `show origin/main:.github/release-lines.json` | 2.49 | 5.14 | 0.48x | 25756 | 25756 |
