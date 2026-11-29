# arks Overload Stress & Chaos Report (`overload`)

- **Generated (UTC):** `2026-11-29T15:41:52Z`
- **arks binary:** `arks version 1.2.0`
- **Stock Git oracle:** `git version 2.43.0`
- **Venue:** `in_docker=True`, `cpus=2`, `cgroup_mem=805306368`, `nofile=1024:1024`
- **Overall survival invariants:** **PASS**

## S1 — Multi-Agent Local `.git` Contention Storm (**PASS**)

| Workers | Mode | Succeeded | Success % | Lock Errs | Ref CAS | Commits/s | p50 (ms) | p95 (ms) | p99 (ms) | `git fsck` | Orphans |
|--------:|------|----------:|----------:|----------:|--------:|----------:|---------:|---------:|---------:|------------|--------:|
| 25 | `stock_git_shared` | 3/25 | 12.0% | 19 | 0 | 27.16 | 69.55 | 83.09 | 95.12 | OK | 0 |
| 25 | `arks_shared` | 4/25 | 16.0% | 5 | 7 | 33.97 | 94.95 | 108.58 | 108.81 | OK | 0 |
| 25 | `arks_coordinated_worktrees` | 25/25 | 100.0% | 0 | 0 | 74.45 | 313.61 | 321.9 | 324.34 | OK | 0 |
| 50 | `stock_git_shared` | 3/50 | 6.0% | 46 | 0 | 19.0 | 121.85 | 137.05 | 138.98 | OK | 0 |
| 50 | `arks_shared` | 4/50 | 8.0% | 41 | 3 | 25.53 | 78.63 | 134.62 | 136.63 | OK | 0 |
| 50 | `arks_coordinated_worktrees` | 50/50 | 100.0% | 0 | 0 | 70.56 | 618.62 | 681.68 | 688.94 | OK | 0 |
| 100 | `stock_git_shared` | 4/100 | 4.0% | 95 | 0 | 12.77 | 130.58 | 244.68 | 264.18 | OK | 0 |
| 100 | `arks_shared` | 9/100 | 9.0% | 63 | 7 | 22.36 | 277.88 | 356.52 | 361.7 | OK | 0 |
| 100 | `arks_coordinated_worktrees` | 100/100 | 100.0% | 0 | 0 | 72.18 | 1064.16 | 1346.3 | 1351.66 | OK | 0 |

## S2 — `arks serve` Connection Saturation, Slowloris & 413 Bombs (**PASS**)

- **Config:** cap=`64`, flood=`256×5`, slowloris=`48`, bombs=`16`
- **Status counts:** `{'200': 194, '503': 1086}` (503 with `Retry-After`: `1086`)
- **Slowloris:** `{'evicted_408': 48}` | **Bombs:** `{'gzip_413': 2, 'gzip_503': 6, 'raw_503': 8}`
- **Latency:** p50=`99.62ms`, p95=`328.05ms`, p99=`440.14ms`
- **Telemetry:** `fd_before=4`, `fd_peak=68`, `fd_after=4` (`fd_delta=0`), `rss_peak=14880 kB`, `threads_peak=66`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'backpressure_503_triggered': True, 'backpressure_503_has_retry_after': True, 'zero_unexpected_5xx': True, 'bombs_blocked_zero_200': True, 'slowloris_evicted_zero_200': True, 'fd_delta_bounded': True, 'git_fsck_ok': True}`

## S3 — All-in-One Forge Mixed Write Storm (**PASS**)

- **Forge writers (180 concurrent):** issues=`{'303': 60}`, comments=`{'303': 60}`, releases=`{'303': 60}` | **Lost updates:** `0` | p95=`1273.97ms`, p99=`1312.02ms`
- **Smart-HTTP push:** `{'ok_disjoint': 12, 'ok_main': 2, 'expected_non_ff': 10}` (missing disjoint branches: `0`)
- **LFS PUT/GET:** `{'ok_verified': 24}` | **SSH `ls-remote`:** `{'ok': 16}` | **Readers:** `{'json_ok': 96, 'status_200': 96}`
- **Telemetry:** `fd_delta=0`, `fd_peak=198`, `rss_peak=33516 kB`, `threads_peak=195`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'zero_lost_updates': True, 'zero_corrupt_json_reads': True, 'all_pushed_branches_present': True, 'git_fsck_ok': True, 'zero_orphan_files': True, 'fd_delta_bounded': True}`

## S5 — Chaos & Failure Injection (**PASS**)

- **S5a (`SIGKILL` ×3 mid-storm):** pass=`True`, persisted=`83`, json_valid=`True`, fsck=`True`, orphan_tmps=`0`
- **S5b (`ENOSPC` disk-full):** `{'executed': True, 'failed_closed': True, 'no_signal_crash': True, 'readme_intact': True, 'fsck_ok': True, 'rc_add': 1, 'rc_commit': 1, 'pass': True}`
- **S5c (`RLIMIT_NOFILE=128`):** `{'nofile_limit': 128, 'attempted_conns': 180, 'connected': 180, 'server_survived': True, 'exit_code': None, 'server_log_tail': 'lap still wins)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload + live HTTP/forge/SSH rebind armed (unix)\narks serve --no-ssh --no-forge listening on http://127.0.0.1:55307/ (dumb_only=false; unauthenticated)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload already armed\narks serve-http: transient accept error on 127.0.0.1:55307 (Too many open files (os error 24)); backing off', 'post_recovery_healthz_200': True, 'pass': True}`
- **S5d (Live `SIGHUP` storm):** `{'sighups_sent': 10, 'client_responses': {'200': 5916}, 'server_survived': True, 'post_healthz_200': True, 'pass': True}`
