# arks Overload Stress & Chaos Report (`overload`)

- **Generated (UTC):** `2026-11-29T15:08:02Z`
- **arks binary:** `arks version 1.2.0`
- **Stock Git oracle:** `git version 2.43.0`
- **Venue:** `in_docker=True`, `cpus=2`, `cgroup_mem=805306368`, `nofile=1024:1024`
- **Overall survival invariants:** **FINDINGS_DETECTED**

## S1 — Multi-Agent Local `.git` Contention Storm (**PASS**)

| Workers | Mode | Succeeded | Success % | Lock Errs | Ref CAS | Commits/s | p50 (ms) | p95 (ms) | p99 (ms) | `git fsck` | Orphans |
|--------:|------|----------:|----------:|----------:|--------:|----------:|---------:|---------:|---------:|------------|--------:|
| 25 | `stock_git_shared` | 2/25 | 8.0% | 22 | 0 | 21.91 | 57.96 | 72.0 | 78.16 | OK | 0 |
| 25 | `arks_shared` | 4/25 | 16.0% | 13 | 3 | 38.37 | 86.01 | 90.22 | 93.51 | OK | 0 |
| 25 | `arks_coordinated_worktrees` | 25/25 | 100.0% | 0 | 0 | 72.6 | 288.01 | 335.16 | 335.87 | OK | 0 |
| 50 | `stock_git_shared` | 3/50 | 6.0% | 45 | 0 | 20.73 | 75.52 | 111.75 | 114.09 | OK | 0 |
| 50 | `arks_shared` | 9/50 | 18.0% | 32 | 2 | 50.12 | 126.41 | 159.44 | 161.99 | OK | 0 |
| 50 | `arks_coordinated_worktrees` | 50/50 | 100.0% | 0 | 0 | 74.27 | 612.06 | 651.97 | 653.07 | OK | 0 |
| 100 | `stock_git_shared` | 7/100 | 7.0% | 91 | 0 | 18.09 | 181.88 | 295.63 | 322.65 | OK | 0 |
| 100 | `arks_shared` | 14/100 | 14.0% | 61 | 7 | 33.51 | 183.26 | 329.84 | 365.12 | OK | 0 |
| 100 | `arks_coordinated_worktrees` | 100/100 | 100.0% | 0 | 0 | 69.77 | 1261.52 | 1385.02 | 1391.47 | OK | 0 |

## S2 — `arks serve` Connection Saturation, Slowloris & 413 Bombs (**PASS**)

- **Config:** cap=`64`, flood=`256×5`, slowloris=`48`, bombs=`16`
- **Status counts:** `{'200': 228, '503': 1052}` (503 with `Retry-After`: `1052`)
- **Slowloris:** `{'completed_200': 48}` | **Bombs:** `{'gzip_503': 7, 'gzip_413': 1, 'raw_503': 5, 'raw_413': 3}`
- **Latency:** p50=`101.39ms`, p95=`353.21ms`, p99=`492.44ms`
- **Telemetry:** `fd_before=4`, `fd_peak=68`, `fd_after=4` (`fd_delta=0`), `rss_peak=10996 kB`, `threads_peak=66`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'backpressure_503_triggered': True, 'backpressure_503_has_retry_after': True, 'zero_unexpected_5xx': True, 'bombs_blocked_zero_200': True, 'fd_delta_bounded': True, 'git_fsck_ok': True}`

## S3 — All-in-One Forge Mixed Write Storm (**PASS**)

- **Forge writers (180 concurrent):** issues=`{'303': 60}`, comments=`{'303': 60}`, releases=`{'303': 60}` | **Lost updates:** `0` | p95=`1585.06ms`, p99=`1599.15ms`
- **Smart-HTTP push:** `{'ok_disjoint': 12, 'ok_main': 2, 'expected_non_ff': 10}` (missing disjoint branches: `0`)
- **LFS PUT/GET:** `{'ok_verified': 24}` | **SSH `ls-remote`:** `{'ok': 16}` | **Readers:** `{'json_ok': 96, 'status_200': 96}`
- **Telemetry:** `fd_delta=0`, `fd_peak=215`, `rss_peak=31016 kB`, `threads_peak=213`
- **Invariants:** `{'server_survived': True, 'post_storm_healthz_200': True, 'zero_lost_updates': True, 'zero_corrupt_json_reads': True, 'all_pushed_branches_present': True, 'git_fsck_ok': True, 'zero_orphan_files': True, 'fd_delta_bounded': True}`

## S5 — Chaos & Failure Injection (**FAIL**)

- **S5a (`SIGKILL` ×3 mid-storm):** pass=`True`, persisted=`79`, json_valid=`True`, fsck=`True`
- **S5b (`ENOSPC` disk-full):** `{'executed': True, 'failed_closed': True, 'no_signal_crash': True, 'readme_intact': True, 'fsck_ok': True, 'rc_add': 1, 'rc_commit': 1, 'pass': True}`
- **S5c (`RLIMIT_NOFILE=128`):** `{'nofile_limit': 128, 'attempted_conns': 180, 'connected': 180, 'server_survived': False, 'exit_code': 1, 'server_log_tail': 'keys → /root/.config/arks/serve.conf (Partial live bind sync; clap still wins)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload + live HTTP/forge/SSH rebind armed (unix)\narks serve --no-ssh --no-forge listening on http://127.0.0.1:42599/ (dumb_only=false; unauthenticated)\narks serve --no-ssh --no-forge: SIGHUP serve-config reload already armed\nerror: io: Too many open files (os error 24)', 'post_recovery_healthz_200': False, 'pass': False}`
- **S5d (Live `SIGHUP` storm):** `{'sighups_sent': 10, 'client_responses': {'200': 5642}, 'server_survived': True, 'post_healthz_200': True, 'pass': True}`
