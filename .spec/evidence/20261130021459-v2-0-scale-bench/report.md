# arks Scale Performance Benchmark Report (`arks-scale-bench/v1`)

- **Generated (UTC):** `2026-11-30T02:14:59Z`
- **arks binary:** `arks version 1.3.0`
- **Stock Git oracle:** `git version 2.43.0`
- **Venue:** `in_docker=True`, `cpus=2`, `cgroup_mem=805306368`
- **Workloads `<= 1.00x` Git:** **21 / 24** (target `>= 20/24`)
- **Workloads `> 1.20x` Git:** **0** (target `0`)
- **Geometric mean ratio (`arks`/`git`):** **0.73x** (target `<= 0.75x`)
- **1,000-commit `repack -ad` pack ratio:** **0.98x** (`arks=637 KB` vs `git=653 KB`, target `<= 1.25x`)
- **Peak child RSS:** `22664 kB` (limit `< 262144 kB` / 256 MiB)
- **Integrity (`git fsck` + `git verify-pack`):** **PASS**
- **All scale targets met:** **PASS**

## Suite A — 10,002-File Monorepo (16 workloads)

| Workload | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | RSS (kB) | Parity | Notes |
|---|---:|---:|---:|---:|---|---|
| `mono_add_initial` (add . (10002 files)) | 1989.19 | 711.28 | **0.36x** | 19704 | OK |  |
| `mono_commit_initial` (commit (initial)) | 193.68 | 42.61 | **0.22x** | 19704 | OK |  |
| `mono_status_clean_loose` (status --porcelain (clean, loose)) | 24.8 | 22.63 | **0.91x** | 19704 | OK |  |
| `mono_ls_files` (ls-files (10k)) | 6.39 | 6.04 | **0.95x** | 19704 | OK |  |
| `mono_grep_literal` (grep literal (10k)) | 76.11 | 56.01 | **0.74x** | 19704 | OK |  |
| `mono_status_dirty` (status --porcelain (dirty)) | 25.38 | 22.78 | **0.9x** | 19704 | OK |  |
| `mono_diff_stat` (diff --stat (50d+4k xdiff)) | 29.27 | 24.36 | **0.83x** | 19704 | OK |  |
| `mono_diff_full` (diff full (50d+4k xdiff)) | 30.91 | 30.47 | **0.99x** | 19704 | OK |  |
| `mono_add_incremental` (add . (incremental 71f)) | 45.61 | 36.83 | **0.81x** | 19704 | OK |  |
| `mono_commit_incremental` (commit (incremental)) | 68.21 | 32.55 | **0.48x** | 19704 | OK |  |
| `mono_repack_10k` (repack -ad (10k loose)) | 1403.46 | 431.27 | **0.31x** | 22664 | OK | pack_kb: git=1331 arks=961 |
| `mono_status_clean_packed` (status --porcelain (clean, packed)) | 41.41 | 25.12 | **0.61x** | 19704 | OK |  |
| `mono_checkout_prev` (checkout HEAD~1 (10k wt)) | 38.26 | 24.23 | **0.63x** | 19704 | OK |  |
| `mono_checkout_main` (checkout main (10k wt)) | 44.54 | 21.43 | **0.48x** | 19704 | OK |  |
| `mono_clone_full` (clone --no-hardlinks (10k)) | 360.97 | 214.81 | **0.6x** | 19704 | OK |  |
| `mono_fsck_full` (fsck --full (10k packed)) | 83.74 | 72.93 | **0.87x** | 19704 | OK |  |

## Suite B — 1,000-Commit Packed Deep History (8 workloads)

| Workload | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | RSS (kB) | Parity | Notes |
|---|---:|---:|---:|---:|---|---|
| `deep_log_50` (log -n 50 --oneline) | 4.6 | 4.57 | **0.99x** | 19704 | OK |  |
| `deep_log_all_1000` (log --oneline (all 1,000)) | 16.58 | 15.73 | **0.95x** | 19704 | OK |  |
| `deep_rev_list_count` (rev-list --count HEAD) | 8.29 | 7.9 | **0.95x** | 19704 | OK |  |
| `deep_log_path` (log -- path (1,000 commits)) | 24.16 | 23.06 | **0.95x** | 19704 | OK |  |
| `deep_blame` (blame file (50 touches)) | 30.14 | 34.28 | **1.14x** | 19704 | OK |  |
| `deep_diff_500` (diff --stat HEAD~500 HEAD) | 7.54 | 7.51 | **1.0x** | 19704 | OK |  |
| `deep_show_250` (show --stat HEAD~250) | 5.05 | 5.55 | **1.1x** | 19704 | OK |  |
| `deep_repack_1000` (repack -ad (1,000 commits)) | 70.23 | 79.72 | **1.14x** | 21928 | OK | pack_kb: git=653 arks=637 |
