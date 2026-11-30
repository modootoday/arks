# arks Scale Performance Benchmark Report (`arks-scale-bench/v1`)

- **Generated (UTC):** `2026-11-29T17:14:27Z`
- **arks binary:** `arks version 1.2.0`
- **Stock Git oracle:** `git version 2.43.0`
- **Venue:** `in_docker=True`, `cpus=2`, `cgroup_mem=805306368`
- **Workloads `<= 1.00x` Git:** **4 / 24** (target `>= 20/24`)
- **Workloads `> 1.20x` Git:** **18** (target `0`)
- **Geometric mean ratio (`arks`/`git`):** **3.011x** (target `<= 0.75x`)
- **1,000-commit `repack -ad` pack ratio:** **8.68x** (`arks=5608 KB` vs `git=646 KB`, target `<= 1.25x`)
- **Peak child RSS:** `42396 kB` (limit `< 262144 kB` / 256 MiB)
- **Integrity (`git fsck` + `git verify-pack`):** **PASS**
- **All scale targets met:** **NOT_YET**

## Suite A — 10,002-File Monorepo (16 workloads)

| Workload | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | RSS (kB) | Parity | Notes |
|---|---:|---:|---:|---:|---|---|
| `mono_add_initial` (add . (10002 files)) | 1851.4 | 671.79 | **0.36x** | 19812 | OK |  |
| `mono_commit_initial` (commit (initial)) | 153.77 | 57.28 | **0.37x** | 19812 | OK |  |
| `mono_status_clean_loose` (status --porcelain (clean, loose)) | 29.05 | 60.96 | **2.1x** | 19812 | OK |  |
| `mono_ls_files` (ls-files (10k)) | 11.04 | 12.91 | **1.17x** | 19812 | OK |  |
| `mono_grep_literal` (grep literal (10k)) | 141.79 | 167.85 | **1.18x** | 19812 | OK |  |
| `mono_status_dirty` (status --porcelain (dirty)) | 32.76 | 53.97 | **1.65x** | 19812 | OK |  |
| `mono_diff_stat` (diff --stat (50d+4k xdiff)) | 24.7 | 40.96 | **1.66x** | 19812 | OK |  |
| `mono_diff_full` (diff full (50d+4k xdiff)) | 26.29 | 48.26 | **1.84x** | 19812 | OK |  |
| `mono_add_incremental` (add . (incremental 71f)) | 46.24 | 62.74 | **1.36x** | 19812 | OK |  |
| `mono_commit_incremental` (commit (incremental)) | 51.47 | 35.03 | **0.68x** | 19812 | OK |  |
| `mono_repack_10k` (repack -ad (10k loose)) | 133.93 | 791.42 | **5.91x** | 23896 | OK | pack_kb: git=1331 arks=1488 |
| `mono_status_clean_packed` (status --porcelain (clean, packed)) | 25.45 | 104.28 | **4.1x** | 19812 | OK |  |
| `mono_checkout_prev` (checkout HEAD~1 (10k wt)) | 41.6 | 139.21 | **3.35x** | 21036 | OK |  |
| `mono_checkout_main` (checkout main (10k wt)) | 41.6 | 131.95 | **3.17x** | 21320 | OK |  |
| `mono_clone_full` (clone --no-hardlinks (10k)) | 421.17 | 286.71 | **0.68x** | 19868 | OK |  |
| `mono_fsck_full` (fsck --full (10k packed)) | 92.41 | 216.43 | **2.34x** | 21636 | OK |  |

## Suite B — 1,000-Commit Packed Deep History (8 workloads)

| Workload | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | RSS (kB) | Parity | Notes |
|---|---:|---:|---:|---:|---|---|
| `deep_log_50` (log -n 50 --oneline) | 4.25 | 114.9 | **27.04x** | 19812 | OK |  |
| `deep_log_all_1000` (log --oneline (all 1,000)) | 16.27 | 1013.73 | **62.31x** | 19812 | OK |  |
| `deep_rev_list_count` (rev-list --count HEAD) | 7.83 | 66.98 | **8.55x** | 19812 | OK |  |
| `deep_log_path` (log -- path (1,000 commits)) | 23.3 | 181.64 | **7.8x** | 19812 | OK |  |
| `deep_blame` (blame file (50 touches)) | 29.59 | 119.36 | **4.03x** | 21068 | OK |  |
| `deep_diff_500` (diff --stat HEAD~500 HEAD) | 7.38 | 64.39 | **8.72x** | 19812 | OK |  |
| `deep_show_250` (show --stat HEAD~250) | 4.89 | 64.87 | **13.27x** | 19812 | OK |  |
| `deep_repack_1000` (repack -ad (1,000 commits)) | 73.9 | 588.29 | **7.96x** | 42396 | OK | pack_kb: git=646 arks=5608 |
