# Cycle 5 (Pack D: R14–R15) Before / After Convergence Receipt

- **Baseline evidence:** `.spec/evidence/20261201172134-v1-dogfood-cycle-5-baseline/` (`v1.3.5` @ `39f54bca`)
- **Convergence evidence:** `.spec/evidence/20261201181541-v1-dogfood-cycle-5-convergence/` (`v1.0` @ `3eba0249`)
- **Plan:** `plan:root/20261201170856`

## Summary Comparison

| Metric | Baseline (`39f54bca`) | Convergence (`3eba0249`) | Delta |
|--------|-----------------------|--------------------------|-------|
| Docker Clean-Room (`R1`–`R15`) | `210/218` | `217/218` | `+7` |
| Host Advisory (`R1`–`R15` + live GitHub probe) | `211/219` | `218/219` | `+7` |
| `R14` (Multi-Session Concurrency, Worktrees, Leases & Stale Locks) | `13/15` | `15/15` | `+2` (**PASS**) |
| `R15` (IDE Drop-In `-z` Porcelain, Unicode, Symlinks, Exec Bits, CRLF & Unborn HEAD) | `12/17` | `17/17` | `+5` (**PASS**) |
| `P0` / `P1` / `P2` / `P3` (Docker) | `1 / 8 / 0 / 1` | `0 / 0 / 0 / 2` | **`P0: 1 -> 0`, `P1: 8 -> 0`** |
| `P0` / `P1` / `P2` / `P3` (Host) | `1 / 8 / 0 / 1` | `0 / 0 / 0 / 1` | **`P0: 1 -> 0`, `P1: 8 -> 0`** |
| `fallback_used` | `0` | `0` | `0` |
| Post-write `git fsck --full --strict` failures | `0/21` | `0/21` | `0` |
| Docker CLI UX & Zero-Kinetic (`verify-v1-cli-ux-docker.py`) | — | `6/6 PASS` | **PASS** |
| Workspace crates / Zero Kinetic | `18` / clean | `18` / clean | unchanged |
| `public-surface-drift-check.py --strict` | — | `0` errors / `0` warnings | **PASS** |
| Symmetry CSVs (`verify/matrices/*.csv`) | — | `Missing=0`, `Partial=0` | **PASS** |
| Live `api.osv.dev` (`Cargo.lock`) | `0/140` CVEs | `0/140` CVEs | **PASS** |
| `cargo package --workspace --no-verify` | `18/18` | `18/18` | **PASS** |

## Root-Cause Fixes Landed (`port/all-active`)

1. **`F-R14-002` (`P0`) + `F-R14-003` (`P1`, `L-cli`) — PR #442:** Switched `arks lease` store opening from per-worktree `repo.git_dir()` to shared `repo.common_dir()` (`crates/arks/src/cmd/lease.rs`) so linked worktrees share one repository coordination domain and cannot bypass sibling leases, and wired `--json` output on `lease grant` / `lease release` matching `LEASE_HELP`.
2. **`F-R15-004`/`005`/`006` (`P1`, `L-cli`) — PR #442:** Updated `pathspec_rel` (`crates/arks/src/cmd/core.rs`) to resolve relative pathspecs lexically from canonicalized `cwd` and avoid canonicalizing symlink leaves on absolute pathspecs, updated `cmd_add` directory check to `symlink_metadata`, and updated `restore_paths_mode` (`crates/arks/src/cmd/branch.rs`) to restore `0o120000` symlinks without dereferencing and apply Unix executable permissions.
3. **`F-R15-007` (`P1`, `L-cli`) — PR #442:** Added `core.fileMode`-aware worktree executable mode checks and HEAD tree mode comparison in `crates/arks/src/cmd/status_report.rs`.
4. **`F-R15-008`/`009`/`010` (`P1`, `L-cli`) — PR #442:** Implemented cached `gitattributes(5)` `EolConfig` (`normalize_checkin` / `normalize_checkout`, honoring `text`, `text=auto`, `eol=crlf`, `eol=lf`, `binary`/`-text`, `core.autocrlf`, `core.eol`, and NUL binary heuristics) in `crates/arks/src/cmd/attr.rs` and wired it across `cmd_add`, `status_report`, `restore_paths_mode`, and `switch_tree` (storing on-disk `meta.len()` in regular index entries), plus isolated CLI integration tests from host system gitconfig via `GIT_CONFIG_NOSYSTEM=1`.
5. **Organic Scale Catch (`P1`, `L-cli`) — PR #446:** When `modootoday/arks` crossed Git's `16,384` packed-object auto-abbreviation threshold during convergence, implemented Git `v2.43.0` `core.abbrev` (`auto` | `no` | `<n>`) and packed-object count auto-scaling (`packfile.c:repo_approximate_object_count` + `object-name.c:repo_find_unique_abbrev_r`) in `crates/arks/src/cmd/shared.rs` and wired it across `rev-parse --short`, `log`/`show`, `rev-list`, and `branch -v`.
6. **Accepted `P3` Residuals:** `F-R6-001` (bare `arks lease inspect` retains G18 concurrency-gate catalog notes asserted by `verify/gates/g018-concurrency-issue-compare/tests/issue_compare.rs`); Docker `F-R7-002` advisory latency sample (`grep -n RefUpdateGate` `66.96ms` vs `40.79ms`, `1.64x` in container; `1.36x` on host).
