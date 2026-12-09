# arks Overload Stress & Chaos Report (`overload`)

- **Generated (UTC):** `2026-11-30T02:21:15Z`
- **arks binary:** `arks version 1.3.0`
- **Stock Git oracle:** `git version 2.43.0`
- **Venue:** `in_docker=True`, `cpus=2`, `cgroup_mem=805306368`, `nofile=1024:1024`
- **Overall survival invariants:** **PASS**

## S1 — Multi-Agent Local `.git` Contention Storm (**PASS**)

| Workers | Mode | Succeeded | Success % | Lock Errs | Ref CAS | Commits/s | p50 (ms) | p95 (ms) | p99 (ms) | `git fsck` | Orphans |
|--------:|------|----------:|----------:|----------:|--------:|----------:|---------:|---------:|---------:|------------|--------:|
| 25 | `stock_git_shared` | 2/25 | 8.0% | 22 | 0 | 28.13 | 40.34 | 55.18 | 57.46 | OK | 0 |
| 25 | `arks_shared` | 3/25 | 12.0% | 15 | 1 | 33.06 | 59.42 | 79.52 | 80.57 | OK | 0 |
| 25 | `arks_coordinated_worktrees` | 25/25 | 100.0% | 0 | 0 | 70.59 | 310.08 | 338.2 | 339.34 | OK | 0 |
| 50 | `stock_git_shared` | 2/50 | 4.0% | 46 | 0 | 13.56 | 111.4 | 125.52 | 132.36 | OK | 0 |
| 50 | `arks_shared` | 5/50 | 10.0% | 32 | 6 | 26.74 | 152.82 | 167.66 | 169.37 | OK | 0 |
| 50 | `arks_coordinated_worktrees` | 50/50 | 100.0% | 0 | 0 | 72.04 | 621.63 | 676.48 | 677.8 | OK | 0 |
| 100 | `stock_git_shared` | 5/100 | 5.0% | 93 | 0 | 15.27 | 121.46 | 258.62 | 274.74 | OK | 0 |
| 100 | `arks_shared` | 6/100 | 6.0% | 75 | 8 | 15.38 | 273.71 | 344.46 | 351.05 | OK | 0 |
| 100 | `arks_coordinated_worktrees` | 100/100 | 100.0% | 0 | 0 | 71.13 | 1205.25 | 1338.39 | 1357.75 | OK | 0 |

## S2 — `arks serve` Connection Saturation, Slowloris & 413 Bombs (**PASS**)

- **Config:** cap=`64`, flood=`256×5`, slowloris=`48`, bombs=`16`
- **Status counts:** `{'200': 219, '503': 1061}` (503 with `Retry-After`: `1061`)
- **Slowloris:** `{'evicted_408': 48}` | **Bombs:** `{'gzip_503': 8, 'raw_503': 8}`
- **Latency:** p50=`93.14ms`, p95=`328.48ms`, p99=`443.26ms`
- **Telemetry:** `fd_before=4`, `fd_peak=68`, `fd_after=4` (`fd_delta=0`), `rss_peak=11772 kB`, `threads_peak=66`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'backpressure_503_triggered': True, 'backpressure_503_has_retry_after': True, 'zero_unexpected_5xx': True, 'bombs_blocked_zero_200': True, 'slowloris_evicted_zero_200': True, 'fd_delta_bounded': True, 'git_fsck_ok': True}`

## S3 — All-in-One Forge Mixed Write Storm (**PASS**)

- **Forge writers (180 concurrent):** issues=`{'303': 60}`, comments=`{'303': 60}`, releases=`{'303': 60}` | **Lost updates:** `0` | p95=`1344.11ms`, p99=`1409.47ms`
- **Smart-HTTP push:** `{'ok_disjoint': 12, 'expected_non_ff': 10, 'ok_main': 2}` (missing disjoint branches: `0`)
- **LFS PUT/GET:** `{'ok_verified': 24}` | **SSH `ls-remote`:** `{'ok': 16}` | **Readers:** `{'json_ok': 96, 'status_200': 96}`
- **Telemetry:** `fd_delta=0`, `fd_peak=172`, `rss_peak=29720 kB`, `threads_peak=169`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'zero_lost_updates': True, 'zero_corrupt_json_reads': True, 'all_pushed_branches_present': True, 'git_fsck_ok': True, 'zero_orphan_files': True, 'fd_delta_bounded': True}`

## S4 — Large Monorepo (10002 files) & Pack/`xdiff` Cap Stress (**PASS**)

| Operation | Stock Git (ms) | Stock Git RSS (kB) | `arks` (ms) | `arks` RSS (kB) | Ratio (`arks`/`git`) |
|---|---:|---:|---:|---:|---:|
| `add_initial` | 2179.09 | 64984 | 633.94 | 64984 | 0.29× |
| `commit_initial` | 134.15 | 64984 | 32.07 | 64984 | 0.24× |
| `status_clean` | 30.87 | 64984 | 23.14 | 64984 | 0.75× |
| `status_dirty` | 26.0 | 64984 | 23.75 | 64984 | 0.91× |
| `diff_stat` | 71.66 | 64984 | 41.29 | 64984 | 0.58× |
| `diff_full` | 56.66 | 64984 | 56.11 | 64984 | 0.99× |
| `add_incremental` | 100.35 | 64984 | 41.1 | 64984 | 0.41× |
| `commit_incremental` | 185.75 | 64984 | 33.17 | 64984 | 0.18× |
| `repack` | 1100.84 | 64984 | 857.98 | 64984 | 0.78× |
| `clone_bare` | 14.14 | 64984 | 4.8 | 64984 | 0.34× |

- **Peak child RSS:** `arks=64984 kB` (limit `< 524288 kB`) | `stock_git=64984 kB`
- **Invariants:** `{'all_arks_ops_exit_zero': True, 'status_clean_parity': True, 'status_dirty_parity': True, 'diff_non_empty': True, 'peak_rss_under_512m': True, 'repo_git_fsck_ok': True, 'clone_git_fsck_ok': True, 'zero_orphan_files': True}`

## S5 — Chaos & Failure Injection (**PASS**)

- **S5a (`SIGKILL` ×3 mid-storm):** pass=`True`, persisted=`71`, json_valid=`True`, fsck=`True`, orphan_tmps=`0`
- **S5b (`ENOSPC` disk-full):** `{'executed': True, 'failed_closed': True, 'no_signal_crash': True, 'readme_intact': True, 'fsck_ok': True, 'rc_add': 1, 'rc_commit': 1, 'pass': True}`
- **S5c (`RLIMIT_NOFILE=128`):** `{'nofile_limit': 128, 'attempted_conns': 180, 'connected': 180, 'server_survived': True, 'exit_code': None, 'server_log_tail': 'lap still wins)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload + live HTTP/forge/SSH rebind armed (unix)\narks serve --no-ssh --no-forge listening on http://127.0.0.1:41937/ (dumb_only=false; unauthenticated)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload already armed\narks serve-http: transient accept error on 127.0.0.1:41937 (Too many open files (os error 24)); backing off', 'post_recovery_healthz_200': True, 'pass': True}`
- **S5d (Live `SIGHUP` storm):** `{'sighups_sent': 10, 'client_responses': {'200': 5105}, 'server_survived': True, 'post_healthz_200': True, 'pass': True}`

## S6 — Long-Running Endurance Soak (300.17s) (**PASS**)

- **HTTP status:** `{'200': 46669}` | **JSON corrupt:** `0` | **SIGHUP reloads:** `9`
- **Forge writes:** `{'issues_accepted': 652, 'comments_accepted': 652, 'persisted_issues': 653, 'persisted_comments': 652, 'write_errors': 0, 'lost_updates': 0}` | **Push:** `{'ok': 196, 'err': 0}` | **LFS:** `{'ok_verified': 196, 'err': 0}` | **SSH:** `{'ok': 142, 'err': 0}`
- **Latency drift:** `p95_q1=2.0ms` → `p95_q4=1.58ms`
- **RSS plateau:** `q2_med=15220 kB` → `q4_med=15636 kB` (`growth=416 kB`, `rss_peak=16764 kB`)
- **Telemetry:** `fd_before=5`, `fd_peak=14`, `fd_after=5` (`fd_delta=0`), `threads_peak=12`
- **Invariants:** `{'server_survived': True, 'post_soak_healthz_200': True, 'zero_unexpected_5xx': True, 'zero_corrupt_reads': True, 'zero_lost_updates': True, 'fd_delta_bounded': True, 'rss_plateau_bounded': True, 'git_fsck_ok': True, 'zero_orphan_files': True}`
