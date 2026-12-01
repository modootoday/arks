# Cycle 6 (Pack E: R16–R17 + R7 Perf) Before / After Convergence Receipt

- **Baseline evidence:** `.spec/evidence/20261201204119-v1-dogfood-cycle-6-baseline/` (`v1.3.6` @ `cf1c4e30`)
- **Convergence evidence:** `.spec/evidence/20261201213238-v1-dogfood-cycle-6-convergence/` (`v1.0` @ `c02a03f3`)
- **Plan:** `plan:root/20261201202000`
- **Release mode:** `BATCH_UNRELEASED` (accumulated under `CHANGELOG.md` `## [Unreleased]` per `.github/release-lines.json` `release_policy` 7-day regular patch cooldown; no tag cut)

## Summary Comparison

| Metric | Baseline (`cf1c4e30`) | Convergence (`c02a03f3`) | Delta |
|--------|-----------------------|--------------------------|-------|
| Docker Clean-Room (`R1`–`R17`, authoritative) | `237/245` | `244/245` | `+7` |
| Host Advisory (`R1`–`R17` + live GitHub probe) | `238/246` | `245/246` | `+7` |
| `R16` (Config `includeIf`, `.gitignore`, Interactive Rebase `--autosquash`, `range-diff`) | `10/15` | `15/15` | `+5` (**PASS**) |
| `R17` (`.mailmap`, `core.hooksPath`, `commit-msg`, Advanced Stash, Worktree Lock, `arks migrate`, `maintenance`) | `10/12` | `12/12` | `+2` (**PASS**) |
| `P0` / `P1` / `P2` / `P3` (Docker) | `0 / 8 / 0 / 2` | `0 / 0 / 0 / 1` | **`P1: 8 -> 0`, `P3: 2 -> 1`** |
| `P0` / `P1` / `P2` / `P3` (Host) | `0 / 8 / 0 / 1` | `0 / 0 / 0 / 1` | **`P1: 8 -> 0`** |
| `fallback_used` | `0` | `0` | `0` |
| Post-write `git fsck --full --strict` failures | `0/26` | `0/26` | `0` |
| Docker CLI UX & Zero-Kinetic (`verify-v1-cli-ux-docker.py`) | — | `6/6 PASS` | **PASS** |
| Workspace crates / Zero Kinetic | `18` / clean | `18` / clean | unchanged |
| `public-surface-drift-check.py --strict` | — | `0` errors / `0` warnings | **PASS** |
| Symmetry CSVs (`verify/matrices/*.csv`) | — | `Missing=0`, `Partial=0` | **PASS** |
| Live `api.osv.dev` (`Cargo.lock`) | `0/140` CVEs | `0/140` CVEs | **PASS** |
| `cargo package --workspace --no-verify` | `18/18` | `18/18` | **PASS** |

## `R7` Read-Path Latency Comparison (Authoritative Docker Clean-Room, `git 2.43.0`)

| Workload | Baseline (`cf1c4e30`) | Convergence (`c02a03f3`) | Stock `git` (Convergence) | Ratio (Before -> After) |
|----------|-----------------------|--------------------------|---------------------------|-------------------------|
| `diff HEAD~5..HEAD --stat` | `30.59 ms` | `22.21 ms` | `22.14 ms` | `2.26x` -> **`1.00x`** |
| `log -n 50 --oneline` | `10.76 ms` | `6.99 ms` | `4.93 ms` | `5.35x` -> **`1.42x`** |
| `grep -n RefUpdateGate` | `66.26 ms` (`F-R7-002 P3`) | `41.88 ms` | `41.99 ms` | `1.64x` -> **`1.00x`** (clears `F-R7-002`) |
| `blame Cargo.toml` | `11.39 ms` | `11.24 ms` | `11.55 ms` | `1.00x` -> **`0.97x`** |
| `diff-tree -r HEAD` | `4.80 ms` | `4.84 ms` | `4.91 ms` | `0.98x` -> **`0.99x`** |
| `show origin/main:.github/release-lines.json` | `4.89 ms` | `4.95 ms` | `4.95 ms` | `0.99x` -> **`1.00x`** |
| `rev-list --count HEAD` | `9.23 ms` | `9.36 ms` | `9.24 ms` | `0.98x` -> **`1.01x`** |
| `status --porcelain` | `26.32 ms` | `28.26 ms` | `19.58 ms` | `0.94x` -> `1.44x` |

Host advisory (`git 2.56.1`) confirmed matching gains: `diff --stat` `33.02 ms (2.06x)` -> `24.00 ms (1.00x)` and `grep -n RefUpdateGate` `66.96 ms (1.58x)` -> `50.48 ms (0.74x)`.

## Root-Cause Fixes Landed (`port/all-active`)

1. **`F-R16-003`..`F-R16-006` (`P1`, `L-core`) — PR #471:** Implemented conditional `[includeIf]` evaluation (`gitdir:`, `gitdir/i:`, `onbranch:`) in `crates/arks-config/src/include_if.rs`, wired recursive expansion with origin/scope tracking into `ConfigSet::load` / `add_file_with_git_dir` (`crates/arks-config/src/set.rs`) and `arks config` (`crates/arks/src/cmd/config.rs`), with cross-OS unit and CLI integration tests (`crates/arks/tests/config_include_if.rs`).
2. **`F-R16-007`, `F-R16-008`, `F-R17-009`, `F-R17-010` (`P1`, `L-cli`) — PR #472:**
   - Added `--autosquash` / `--no-autosquash` and `rebase.autoSquash` support plus `fixup -C` / `fixup -c` (`amend!`) todo reordering in `crates/arks/src/cmd/rebase.rs`.
   - Aligned locked `worktree remove` / `worktree move` refusal exit code to `128` via `CliError::fatal` (`crates/arks/src/cmd/worktree.rs`).
   - Added `run_commit_msg_hook` in `crates/arks/src/cmd/hooks.rs` (wired into `commit.rs` and `merge.rs`) writing `<git_dir>/COMMIT_EDITMSG`, passing the path as `$1`, reading back hook edits, and resolving Git-for-Windows `sh.exe` / `sh` on Windows hosts instead of the WSL `bash.exe` stub.
   - Persisted `pull_requests[]` into `ForgeStore` schema and honored GitHub `releases[].tag_name` / `name` / `body` in `arks migrate` (`crates/arks/src/cmd/ergonomics.rs`).
3. **`F-R7-002` (`P3`) + `R7` Hotspots (`L-cli`) — PR #480:**
   - Added Boyer-Moore-Horspool literal prefiltering, 8-thread work-stealing with deterministic sorted output, and a zero-allocation literal fast path in `crates/arks/src/cmd/grep.rs`.
   - Added linear-space zero-trace Myers `stat_counts` with line-aligned prefix/suffix trimming and FNV-1a interning in `crates/arks/src/cmd/diffcore/{xdiff.rs,emit.rs}`.
   - Lazy-loaded pack chunk 0 in `PackReader::open` (`crates/arks-pack/src/pack/reader.rs`), removed redundant heap allocations in `scan_loose_bucket` (`crates/arks-store/src/fs.rs`), and reused already-loaded `ConfigSet` in `log_cmd.rs` via `default_abbrev_len_with_cfg` (`crates/arks/src/cmd/shared.rs`).
4. **Accepted `P3` Residual:** `F-R6-001` (bare `arks lease inspect` retains G18 concurrency-gate catalog notes asserted by `verify/gates/g018-concurrency-issue-compare/tests/issue_compare.rs`).
