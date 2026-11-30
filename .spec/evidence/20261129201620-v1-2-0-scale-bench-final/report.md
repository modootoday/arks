# arks Scale Performance Benchmark Report (`arks-scale-bench/v1`)

- **Generated (UTC):** `2026-11-29T20:16:20Z`
- **arks binary:** `arks version 1.2.0`
- **Stock Git oracle:** `git version 2.43.0`
- **Venue:** `in_docker=True`, `cpus=2`, `cgroup_mem=805306368`
- **Workloads `<= 1.00x` Git:** **22 / 24** (target `>= 20/24`)
- **Workloads `> 1.20x` Git:** **0** (target `0`)
- **Geometric mean ratio (`arks`/`git`):** **0.697x** (target `<= 0.75x`)
- **1,000-commit `repack -ad` pack ratio:** **0.98x** (`arks=637 KB` vs `git=653 KB`, target `<= 1.25x`)
- **Peak child RSS:** `22440 kB` (limit `< 262144 kB` / 256 MiB)
- **Integrity (`git fsck` + `git verify-pack`):** **PASS**
- **All scale targets met:** **PASS**

## Suite A — 10,002-File Monorepo (16 workloads)

| Workload | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | RSS (kB) | Parity | Notes |
|---|---:|---:|---:|---:|---|---|
| `mono_add_initial` (add . (10002 files)) | 1782.3 | 823.9 | **0.46x** | 19816 | OK |  |
| `mono_commit_initial` (commit (initial)) | 132.92 | 33.82 | **0.25x** | 19816 | OK |  |
| `mono_status_clean_loose` (status --porcelain (clean, loose)) | 29.93 | 23.87 | **0.8x** | 19816 | OK |  |
| `mono_ls_files` (ls-files (10k)) | 6.19 | 4.56 | **0.74x** | 19816 | OK |  |
| `mono_grep_literal` (grep literal (10k)) | 87.94 | 66.36 | **0.75x** | 19816 | OK |  |
| `mono_status_dirty` (status --porcelain (dirty)) | 25.66 | 23.61 | **0.92x** | 19816 | OK |  |
| `mono_diff_stat` (diff --stat (50d+4k xdiff)) | 33.96 | 24.74 | **0.73x** | 19816 | OK |  |
| `mono_diff_full` (diff full (50d+4k xdiff)) | 31.87 | 31.26 | **0.98x** | 19816 | OK |  |
| `mono_add_incremental` (add . (incremental 71f)) | 48.29 | 36.4 | **0.75x** | 19816 | OK |  |
| `mono_commit_incremental` (commit (incremental)) | 69.96 | 28.31 | **0.4x** | 19816 | OK |  |
| `mono_repack_10k` (repack -ad (10k loose)) | 1446.83 | 421.11 | **0.29x** | 22440 | OK | pack_kb: git=1331 arks=961 |
| `mono_status_clean_packed` (status --porcelain (clean, packed)) | 28.74 | 23.27 | **0.81x** | 19816 | OK |  |
| `mono_checkout_prev` (checkout HEAD~1 (10k wt)) | 43.23 | 22.67 | **0.52x** | 19816 | OK |  |
| `mono_checkout_main` (checkout main (10k wt)) | 44.75 | 22.62 | **0.51x** | 19816 | OK |  |
| `mono_clone_full` (clone --no-hardlinks (10k)) | 382.12 | 214.42 | **0.56x** | 19816 | OK |  |
| `mono_fsck_full` (fsck --full (10k packed)) | 78.54 | 64.32 | **0.82x** | 19816 | OK |  |

## Suite B — 1,000-Commit Packed Deep History (8 workloads)

| Workload | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | RSS (kB) | Parity | Notes |
|---|---:|---:|---:|---:|---|---|
| `deep_log_50` (log -n 50 --oneline) | 3.98 | 4.1 | **1.03x** | 19816 | OK |  |
| `deep_log_all_1000` (log --oneline (all 1,000)) | 18.46 | 13.08 | **0.71x** | 19816 | OK |  |
| `deep_rev_list_count` (rev-list --count HEAD) | 7.57 | 6.99 | **0.92x** | 19816 | OK |  |
| `deep_log_path` (log -- path (1,000 commits)) | 21.9 | 22.2 | **1.01x** | 19816 | OK |  |
| `deep_blame` (blame file (50 touches)) | 26.7 | 26.52 | **0.99x** | 19816 | OK |  |
| `deep_diff_500` (diff --stat HEAD~500 HEAD) | 6.71 | 6.46 | **0.96x** | 19816 | OK |  |
| `deep_show_250` (show --stat HEAD~250) | 5.28 | 4.9 | **0.93x** | 19816 | OK |  |
| `deep_repack_1000` (repack -ad (1,000 commits)) | 67.14 | 66.64 | **0.99x** | 21796 | OK | pack_kb: git=653 arks=637 |
