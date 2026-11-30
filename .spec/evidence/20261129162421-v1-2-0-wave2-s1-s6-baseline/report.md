# arks Overload Stress & Chaos Report (`overload`)

- **Generated (UTC):** `2026-11-29T16:24:21Z`
- **arks binary:** `arks version 1.2.0`
- **Stock Git oracle:** `git version 2.43.0`
- **Venue:** `in_docker=True`, `cpus=2`, `cgroup_mem=536870912`, `nofile=1024:1024`
- **Overall survival invariants:** **PASS**

## S1 — Multi-Agent Local `.git` Contention Storm (**PASS**)

| Workers | Mode | Succeeded | Success % | Lock Errs | Ref CAS | Commits/s | p50 (ms) | p95 (ms) | p99 (ms) | `git fsck` | Orphans |
|--------:|------|----------:|----------:|----------:|--------:|----------:|---------:|---------:|---------:|------------|--------:|
| 25 | `stock_git_shared` | 2/25 | 8.0% | 22 | 0 | 22.44 | 63.27 | 77.51 | 78.0 | OK | 0 |
| 25 | `arks_shared` | 2/25 | 8.0% | 20 | 0 | 28.95 | 35.8 | 56.58 | 59.98 | OK | 0 |
| 25 | `arks_coordinated_worktrees` | 25/25 | 100.0% | 0 | 0 | 67.48 | 326.2 | 358.07 | 360.12 | OK | 0 |
| 50 | `stock_git_shared` | 3/50 | 6.0% | 46 | 0 | 18.64 | 101.75 | 134.36 | 139.8 | OK | 0 |
| 50 | `arks_shared` | 8/50 | 16.0% | 30 | 4 | 39.61 | 110.63 | 180.86 | 183.77 | OK | 0 |
| 50 | `arks_coordinated_worktrees` | 50/50 | 100.0% | 0 | 0 | 73.77 | 593.51 | 656.1 | 659.52 | OK | 0 |
| 100 | `stock_git_shared` | 6/100 | 6.0% | 92 | 0 | 16.66 | 261.69 | 322.29 | 326.85 | OK | 0 |
| 100 | `arks_shared` | 8/100 | 8.0% | 79 | 6 | 24.12 | 169.25 | 263.78 | 290.63 | OK | 0 |
| 100 | `arks_coordinated_worktrees` | 100/100 | 100.0% | 0 | 0 | 71.89 | 1177.09 | 1297.12 | 1335.52 | OK | 0 |

## S2 — `arks serve` Connection Saturation, Slowloris & 413 Bombs (**PASS**)

- **Config:** cap=`64`, flood=`256×5`, slowloris=`48`, bombs=`16`
- **Status counts:** `{'200': 220, '503': 1060}` (503 with `Retry-After`: `1060`)
- **Slowloris:** `{'evicted_408': 48}` | **Bombs:** `{'gzip_503': 6, 'raw_503': 8, 'gzip_413': 2}`
- **Latency:** p50=`92.92ms`, p95=`339.35ms`, p99=`468.94ms`
- **Telemetry:** `fd_before=4`, `fd_peak=68`, `fd_after=4` (`fd_delta=0`), `rss_peak=14824 kB`, `threads_peak=66`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'backpressure_503_triggered': True, 'backpressure_503_has_retry_after': True, 'zero_unexpected_5xx': True, 'bombs_blocked_zero_200': True, 'slowloris_evicted_zero_200': True, 'fd_delta_bounded': True, 'git_fsck_ok': True}`

## S3 — All-in-One Forge Mixed Write Storm (**PASS**)

- **Forge writers (180 concurrent):** issues=`{'303': 60}`, comments=`{'303': 60}`, releases=`{'303': 60}` | **Lost updates:** `0` | p95=`1281.19ms`, p99=`1343.62ms`
- **Smart-HTTP push:** `{'ok_main': 1, 'ok_disjoint': 12, 'expected_non_ff': 11}` (missing disjoint branches: `0`)
- **LFS PUT/GET:** `{'ok_verified': 24}` | **SSH `ls-remote`:** `{'ok': 16}` | **Readers:** `{'json_ok': 96, 'status_200': 96}`
- **Telemetry:** `fd_delta=0`, `fd_peak=212`, `rss_peak=30644 kB`, `threads_peak=209`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'zero_lost_updates': True, 'zero_corrupt_json_reads': True, 'all_pushed_branches_present': True, 'git_fsck_ok': True, 'zero_orphan_files': True, 'fd_delta_bounded': True}`

## S4 — Large Monorepo (10002 files) & Pack/`xdiff` Cap Stress (**PASS**)

| Operation | Stock Git (ms) | Stock Git RSS (kB) | `arks` (ms) | `arks` RSS (kB) | Ratio (`arks`/`git`) |
|---|---:|---:|---:|---:|---:|
| `add_initial` | 3965.19 | 65092 | 787.97 | 65092 | 0.2× |
| `commit_initial` | 156.23 | 65092 | 30.0 | 65092 | 0.19× |
| `status_clean` | 32.4 | 65092 | 114.52 | 65092 | 3.53× |
| `status_dirty` | 37.0 | 65092 | 119.33 | 65092 | 3.23× |
| `diff_stat` | 65.89 | 65092 | 216.44 | 65092 | 3.28× |
| `diff_full` | 91.35 | 65092 | 237.97 | 65092 | 2.61× |
| `add_incremental` | 180.4 | 65092 | 107.23 | 65092 | 0.59× |
| `commit_incremental` | 135.24 | 65092 | 33.08 | 65092 | 0.24× |
| `repack` | 994.02 | 65092 | 1094.2 | 65092 | 1.1× |
| `clone_bare` | 12.91 | 65092 | 5.02 | 65092 | 0.39× |

- **Peak child RSS:** `arks=65092 kB` (limit `< 524288 kB`) | `stock_git=65092 kB`
- **Invariants:** `{'all_arks_ops_exit_zero': True, 'status_clean_parity': True, 'status_dirty_parity': True, 'diff_non_empty': True, 'peak_rss_under_512m': True, 'repo_git_fsck_ok': True, 'clone_git_fsck_ok': True, 'zero_orphan_files': True}`

## S5 — Chaos & Failure Injection (**PASS**)

- **S5a (`SIGKILL` ×3 mid-storm):** pass=`True`, persisted=`80`, json_valid=`True`, fsck=`True`, orphan_tmps=`0`
- **S5b (`ENOSPC` disk-full):** `{'executed': True, 'failed_closed': True, 'no_signal_crash': True, 'readme_intact': True, 'fsck_ok': True, 'rc_add': 1, 'rc_commit': 1, 'pass': True}`
- **S5c (`RLIMIT_NOFILE=128`):** `{'nofile_limit': 128, 'attempted_conns': 180, 'connected': 180, 'server_survived': True, 'exit_code': None, 'server_log_tail': 'lap still wins)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload + live HTTP/forge/SSH rebind armed (unix)\narks serve --no-ssh --no-forge listening on http://127.0.0.1:34651/ (dumb_only=false; unauthenticated)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload already armed\narks serve-http: transient accept error on 127.0.0.1:34651 (Too many open files (os error 24)); backing off', 'post_recovery_healthz_200': True, 'pass': True}`
- **S5d (Live `SIGHUP` storm):** `{'sighups_sent': 10, 'client_responses': {'200': 6022}, 'server_survived': True, 'post_healthz_200': True, 'pass': True}`

## S6 — Long-Running Endurance Soak (300.15s) (**PASS**)

- **HTTP status:** `{'200': 46467}` | **JSON corrupt:** `0` | **SIGHUP reloads:** `9`
- **Forge writes:** `{'issues_accepted': 653, 'comments_accepted': 653, 'persisted_issues': 654, 'persisted_comments': 653, 'write_errors': 0, 'lost_updates': 0}` | **Push:** `{'ok': 196, 'err': 0}` | **LFS:** `{'ok_verified': 196, 'err': 0}` | **SSH:** `{'ok': 143, 'err': 0}`
- **Latency drift:** `p95_q1=1.6ms` → `p95_q4=4.89ms`
- **RSS plateau:** `q2_med=16596 kB` → `q4_med=24172 kB` (`growth=7576 kB`, `rss_peak=26264 kB`)
- **Telemetry:** `fd_before=5`, `fd_peak=15`, `fd_after=5` (`fd_delta=0`), `threads_peak=12`
- **Invariants:** `{'server_survived': True, 'post_soak_healthz_200': True, 'zero_unexpected_5xx': True, 'zero_corrupt_reads': True, 'zero_lost_updates': True, 'fd_delta_bounded': True, 'rss_plateau_bounded': True, 'git_fsck_ok': True, 'zero_orphan_files': True}`
