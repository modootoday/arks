# arks Overload Stress & Chaos Report (`overload`)

- **Generated (UTC):** `2026-11-29T16:48:22Z`
- **arks binary:** `arks version 1.2.0`
- **Stock Git oracle:** `git version 2.43.0`
- **Venue:** `in_docker=True`, `cpus=2`, `cgroup_mem=536870912`, `nofile=1024:1024`
- **Overall survival invariants:** **PASS**

## S1 — Multi-Agent Local `.git` Contention Storm (**PASS**)

| Workers | Mode | Succeeded | Success % | Lock Errs | Ref CAS | Commits/s | p50 (ms) | p95 (ms) | p99 (ms) | `git fsck` | Orphans |
|--------:|------|----------:|----------:|----------:|--------:|----------:|---------:|---------:|---------:|------------|--------:|
| 25 | `stock_git_shared` | 2/25 | 8.0% | 20 | 0 | 18.27 | 61.38 | 77.74 | 85.81 | OK | 0 |
| 25 | `arks_shared` | 3/25 | 12.0% | 13 | 0 | 33.03 | 73.78 | 81.65 | 81.91 | OK | 0 |
| 25 | `arks_coordinated_worktrees` | 25/25 | 100.0% | 0 | 0 | 77.02 | 300.4 | 311.4 | 315.88 | OK | 0 |
| 50 | `stock_git_shared` | 2/50 | 4.0% | 46 | 0 | 15.36 | 72.7 | 105.47 | 109.88 | OK | 0 |
| 50 | `arks_shared` | 3/50 | 6.0% | 42 | 2 | 18.4 | 117.93 | 134.08 | 136.09 | OK | 0 |
| 50 | `arks_coordinated_worktrees` | 50/50 | 100.0% | 0 | 0 | 71.94 | 587.9 | 660.81 | 671.54 | OK | 0 |
| 100 | `stock_git_shared` | 4/100 | 4.0% | 95 | 0 | 12.47 | 133.68 | 265.87 | 282.25 | OK | 0 |
| 100 | `arks_shared` | 11/100 | 11.0% | 65 | 3 | 29.44 | 152.75 | 323.82 | 334.92 | OK | 0 |
| 100 | `arks_coordinated_worktrees` | 100/100 | 100.0% | 0 | 0 | 71.0 | 993.38 | 1305.03 | 1329.72 | OK | 0 |

## S2 — `arks serve` Connection Saturation, Slowloris & 413 Bombs (**PASS**)

- **Config:** cap=`64`, flood=`256×5`, slowloris=`48`, bombs=`16`
- **Status counts:** `{'200': 190, '503': 1090}` (503 with `Retry-After`: `1090`)
- **Slowloris:** `{'evicted_408': 48}` | **Bombs:** `{'gzip_503': 8, 'raw_413': 1, 'raw_503': 7}`
- **Latency:** p50=`93.79ms`, p95=`291.04ms`, p99=`376.69ms`
- **Telemetry:** `fd_before=4`, `fd_peak=68`, `fd_after=4` (`fd_delta=0`), `rss_peak=10828 kB`, `threads_peak=66`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'backpressure_503_triggered': True, 'backpressure_503_has_retry_after': True, 'zero_unexpected_5xx': True, 'bombs_blocked_zero_200': True, 'slowloris_evicted_zero_200': True, 'fd_delta_bounded': True, 'git_fsck_ok': True}`

## S3 — All-in-One Forge Mixed Write Storm (**PASS**)

- **Forge writers (180 concurrent):** issues=`{'303': 60}`, comments=`{'303': 60}`, releases=`{'303': 60}` | **Lost updates:** `0` | p95=`1265.83ms`, p99=`1294.56ms`
- **Smart-HTTP push:** `{'ok_disjoint': 12, 'ok_main': 3, 'expected_non_ff': 9}` (missing disjoint branches: `0`)
- **LFS PUT/GET:** `{'ok_verified': 24}` | **SSH `ls-remote`:** `{'ok': 16}` | **Readers:** `{'json_ok': 96, 'status_200': 96}`
- **Telemetry:** `fd_delta=0`, `fd_peak=172`, `rss_peak=28712 kB`, `threads_peak=169`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'zero_lost_updates': True, 'zero_corrupt_json_reads': True, 'all_pushed_branches_present': True, 'git_fsck_ok': True, 'zero_orphan_files': True, 'fd_delta_bounded': True}`

## S4 — Large Monorepo (10002 files) & Pack/`xdiff` Cap Stress (**PASS**)

| Operation | Stock Git (ms) | Stock Git RSS (kB) | `arks` (ms) | `arks` RSS (kB) | Ratio (`arks`/`git`) |
|---|---:|---:|---:|---:|---:|
| `add_initial` | 2161.26 | 64616 | 2749.87 | 64616 | 1.27× |
| `commit_initial` | 188.26 | 64616 | 33.26 | 64616 | 0.18× |
| `status_clean` | 25.21 | 64616 | 56.58 | 64616 | 2.24× |
| `status_dirty` | 39.19 | 64616 | 58.37 | 64616 | 1.49× |
| `diff_stat` | 58.78 | 64616 | 53.71 | 64616 | 0.91× |
| `diff_full` | 89.68 | 64616 | 68.93 | 64616 | 0.77× |
| `add_incremental` | 98.61 | 64616 | 66.59 | 64616 | 0.68× |
| `commit_incremental` | 214.94 | 64616 | 32.62 | 64616 | 0.15× |
| `repack` | 1072.4 | 64616 | 1183.34 | 64616 | 1.1× |
| `clone_bare` | 15.41 | 64616 | 4.51 | 64616 | 0.29× |

- **Peak child RSS:** `arks=64616 kB` (limit `< 524288 kB`) | `stock_git=64616 kB`
- **Invariants:** `{'all_arks_ops_exit_zero': True, 'status_clean_parity': True, 'status_dirty_parity': True, 'diff_non_empty': True, 'peak_rss_under_512m': True, 'repo_git_fsck_ok': True, 'clone_git_fsck_ok': True, 'zero_orphan_files': True}`

## S5 — Chaos & Failure Injection (**PASS**)

- **S5a (`SIGKILL` ×3 mid-storm):** pass=`True`, persisted=`86`, json_valid=`True`, fsck=`True`, orphan_tmps=`0`
- **S5b (`ENOSPC` disk-full):** `{'executed': True, 'failed_closed': True, 'no_signal_crash': True, 'readme_intact': True, 'fsck_ok': True, 'rc_add': 1, 'rc_commit': 1, 'pass': True}`
- **S5c (`RLIMIT_NOFILE=128`):** `{'nofile_limit': 128, 'attempted_conns': 180, 'connected': 180, 'server_survived': True, 'exit_code': None, 'server_log_tail': 'lap still wins)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload + live HTTP/forge/SSH rebind armed (unix)\narks serve --no-ssh --no-forge listening on http://127.0.0.1:41833/ (dumb_only=false; unauthenticated)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload already armed\narks serve-http: transient accept error on 127.0.0.1:41833 (Too many open files (os error 24)); backing off', 'post_recovery_healthz_200': True, 'pass': True}`
- **S5d (Live `SIGHUP` storm):** `{'sighups_sent': 10, 'client_responses': {'200': 5623}, 'server_survived': True, 'post_healthz_200': True, 'pass': True}`

## S6 — Long-Running Endurance Soak (300.28s) (**PASS**)

- **HTTP status:** `{'200': 46898}` | **JSON corrupt:** `0` | **SIGHUP reloads:** `9`
- **Forge writes:** `{'issues_accepted': 654, 'comments_accepted': 654, 'persisted_issues': 655, 'persisted_comments': 654, 'write_errors': 0, 'lost_updates': 0}` | **Push:** `{'ok': 196, 'err': 0}` | **LFS:** `{'ok_verified': 196, 'err': 0}` | **SSH:** `{'ok': 143, 'err': 0}`
- **Latency drift:** `p95_q1=1.52ms` → `p95_q4=1.18ms`
- **RSS plateau:** `q2_med=14004 kB` → `q4_med=13768 kB` (`growth=0.0 kB`, `rss_peak=14200 kB`)
- **Telemetry:** `fd_before=5`, `fd_peak=14`, `fd_after=5` (`fd_delta=0`), `threads_peak=11`
- **Invariants:** `{'server_survived': True, 'post_soak_healthz_200': True, 'zero_unexpected_5xx': True, 'zero_corrupt_reads': True, 'zero_lost_updates': True, 'fd_delta_bounded': True, 'rss_plateau_bounded': True, 'git_fsck_ok': True, 'zero_orphan_files': True}`
