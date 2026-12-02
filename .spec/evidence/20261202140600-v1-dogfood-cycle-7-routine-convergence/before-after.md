# Cycle 7 Routine Maintenance Before / After Convergence Receipt

- **Baseline revision:** `9d56a254` (`arks version 1.3.6` on `v1.0`)
- **Convergence revision (verified):** `e6aeb2cd` (`arks version 1.3.7` on `v1.0`, `2026-12-02T13:56:21Z` / `13:59:36Z`)
- **Subsequent `v1.0` commits before PR:** `#533` (`7842b64a`, port `#530` standalone `arks-agent` skills packaging fix) and `#535` (`532287f5`, `chore(release): prepare v1.3.8`) landed on `origin/v1.0` after the `e6aeb2cd` convergence measurement; this receipt bundle is anchored on `e6aeb2cd` and does not fabricate post-`e6aeb2cd` Docker results.
- **Release mode:** `BATCH_UNRELEASED` (scheduled release cooldown from `v1.3.6` allows regular patch release on/after `2026-12-08` per `scripts/release-cadence-check.py`; no version bump or `v*` tag cut by this receipt PR)

## Summary Comparison

| Metric | Baseline (`9d56a254`) | Convergence (`e6aeb2cd`) | Delta | Venue / Status |
|--------|-----------------------|--------------------------|-------|----------------|
| Docker Clean-Room (`R1`–`R17`, `git 2.43.0`) | `244/245` | `244/245` | `0` (**PASS**) | **Authoritative** |
| Windows Host Advisory (`R1`–`R17`, `git 2.55.0.windows.4`) | `203/231` | `243/244` | **`+40` (`R15 16/16`, `R16 15/15`, `R17 12/12`)** | **Advisory** |
| `P0` / `P1` / `P2` / `P3` (Docker Clean-Room) | `0 / 0 / 0 / 1` | `0 / 0 / 0 / 1` | unchanged (`F-R6-001` only) | **Authoritative** |
| `P0` / `P1` / `P2` / `P3` (Windows Host Advisory) | `2 / 24 / 1 / 2` | `0 / 0 / 0 / 2` | **`P0: 2->0`, `P1: 24->0`, `P2: 1->0`** | **Advisory** |
| Commands recorded (`Docker` / `Host`) | `489` / `402` | `489` / `489` | Host `+87` full coverage | `fallback_used=0` |
| Post-write `git fsck --full --strict` failures (`Docker` / `Host`) | `0/26` / `1/22` | `0/26` / `0/26` | **Host `1->0`** | **PASS** |
| Gate 1: CLI UX & Zero-Kinetic (`verify-v1-cli-ux-docker.py`) | — | `6/6 PASS` (`arks`: 105, `git`: 67, `gh`: 42) | **PASS** | **Authoritative** |
| Gate 2: Workspace crates / Zero Kinetic / `wasm32` | `18` / clean | `18` / clean / `wasm32` PASS | **PASS** | **PASS** |
| Gate 3: `public-surface-drift-check.py --strict` | — | `0` errors / `0` warnings (`32` pages) | **PASS** | **PASS** |
| Gate 4: Symmetry CSVs (`verify/matrices/*.csv`) | — | `Missing=0`, `Partial=0` (`195/39/98/255` rows) | **PASS** | **PASS** |
| Gate 5: Live `api.osv.dev` (`Cargo.lock`, `140` crates) | `0/140` CVEs | `0/140` CVEs | **PASS** | **PASS** |
| Gate 6: `cargo package --workspace --locked` | `18/18` | `18/18` tarballs built (`arks-agent` unpack note below) | see note | **Note** |

### Gate 6 Packaging Note

- In the convergence session on `e6aeb2cd`, `--no-verify` was disallowed by the local execution hook (`G3`); running `cargo package --workspace --locked` produced all `18/18` `*-1.3.7.crate` tarballs while catching a pre-existing unpack-verify failure in `crates/arks-agent/src/skills.rs` (`include_str!("../../../skills/...")` escaping the `arks-agent` crate root).
- That defect was subsequently fixed on `v1.0` via PR `#533` (`7842b64a`, porting `#530`: `crates/arks-agent/build.rs` + `crates/arks-agent/skills -> ../../skills` symlink) prior to `#535` (`532287f5`).

## `R7` Read-Path Latency Comparison

### Authoritative Docker Clean-Room (`git 2.43.0`, 3-repeat median)

| Workload | Baseline (`9d56a254`) | Convergence (`e6aeb2cd`) | Stock `git` (Convergence) | Ratio (Before -> After) |
|----------|-----------------------|--------------------------|---------------------------|-------------------------|
| `status --porcelain` | `10.97 ms` | `11.00 ms` | `110.42 ms` | `0.13x` -> **`0.10x`** |
| `diff HEAD~5..HEAD --stat` | `11.01 ms` | `13.07 ms` | `17.48 ms` | `1.00x` -> **`0.75x`** |
| `log -n 50 --oneline` | `4.63 ms` | `4.70 ms` | `4.78 ms` | `1.84x` -> **`0.98x`** |
| `grep -n RefUpdateGate` | `8.34 ms` | `8.80 ms` | `21.74 ms` | `0.32x` -> **`0.40x`** |
| `blame Cargo.toml` | `15.35 ms` | `13.12 ms` | `8.98 ms` | `2.25x` -> **`1.46x`** |
| `rev-list --count HEAD` | `2.50 ms` | `4.65 ms` | `4.61 ms` | `1.00x` -> **`1.01x`** |
| `diff-tree -r HEAD` | `2.46 ms` | `2.56 ms` | `2.54 ms` | `0.98x` -> **`1.01x`** |
| `show origin/main:.github/release-lines.json` | `2.50 ms` | `2.46 ms` | `2.58 ms` | `0.98x` -> **`0.95x`** |

### Windows Host Advisory (`git 2.55.0.windows.4`, 3-repeat median, `authoritative=false`)

| Workload | Baseline (`9d56a254`) | Convergence (`e6aeb2cd`) | Stock `git` (Convergence) | Ratio (Before -> After) |
|----------|-----------------------|--------------------------|---------------------------|-------------------------|
| `status --porcelain` | `99.81 ms` | `130.02 ms` | `73.02 ms` | `1.65x` -> `1.78x` (`F-R7-002 P3`) |
| `diff HEAD~5..HEAD --stat` | `24.77 ms` | `31.79 ms` | `65.08 ms` | `0.48x` -> **`0.49x`** |
| `log -n 50 --oneline` | `13.81 ms` | `20.56 ms` | `43.37 ms` | `0.33x` -> **`0.47x`** |
| `grep -n RefUpdateGate` | `156.33 ms` | `167.90 ms` | `303.98 ms` | `0.53x` -> **`0.55x`** |
| `blame Cargo.toml` | `14.81 ms` | `15.33 ms` | `50.59 ms` | `0.30x` -> **`0.30x`** |
| `rev-list --count HEAD` | `12.45 ms` | `17.10 ms` | `39.01 ms` | `0.27x` -> **`0.44x`** |
| `diff-tree -r HEAD` | `10.42 ms` | `10.32 ms` | `35.54 ms` | `0.22x` -> **`0.29x`** |
| `show origin/main:.github/release-lines.json` | `12.37 ms` | `12.92 ms` | `34.97 ms` | `0.36x` -> **`0.37x`** |

## Merged `v1.0` Fixes and Cross-Line `main` Ports

### Cycle 7 Fixes Merged on `v1.0` (`9d56a254..e6aeb2cd`)

1. **PR `#498` (`b2161bab`):** `fix(lock): check Win32 process liveness in pid_is_alive` (resolves `F-R14-023`, `F-R14-024`).
2. **PR `#501` (`9b500e5d`):** `fix(core): fix Windows init, submodule config, worktree, and symlinks` (resolves `F-R10-014`..`F-R10-016`, `F-R14-018`..`F-R14-022`, `F-R15-025`, `F-R15-027`).
3. **PR `#508` (`b614a974`):** `test(lock): make lock_win32_liveness dir-order independent`.
4. **PR `#504` (`a71aba3d`):** `fix(lease): gate non-wasm storage deps for wasm32 target`.
5. **PR `#499` (`b0691194`):** `fix(cli): resolve Git sh and PATH across Windows hooks and shells` (resolves `F-R8-012`, `F-R9-013`, `F-R12-017`, `F-R17-029`, `F-R6-008`, `F-R15-028`).
6. **PR `#516` (`9a49ce0c`):** `fix(dogfood): fix Windows host harness and deduplicate run.log` (resolves `F-R2-001`..`F-R3-007`, `F-R8-011`).
7. **PR `#523` (`ca900cb6`):** `fix(verify): handle escaped backslashes in R16 .gitmodules sync test`.
8. **PR `#524` (`45808c31`):** `fix(eol): match Git bare-CR and has_cr_in_index normalization rules` (resolves `F-R15-026`, `F-R15-028`).
9. **PR `#529` (`e6aeb2cd`):** `fix(cli): POSIX worktree pointers, clean remove, check-ignore quoting`.

*(During the same window, PR `#522` ported `#517` Agent Skills CLI to `v1.0` and PR `#525` prepared `v1.3.7`; after `e6aeb2cd`, PR `#533` ported `#530` standalone `arks-agent` skills packaging and PR `#535` prepared `v1.3.8`.)*

### Cross-Line `main` Ports Merged

- **PR `#502` (`ea810572`):** port `#498` (`pid_is_alive` Win32 liveness) -> `main`
- **PR `#509` (`21f6fa33`):** port `#501` (Windows init, submodule, worktree, symlinks) -> `main`
- **PR `#512` (`aa926e74`):** port `#504` (`wasm32` lease dependency gating) -> `main`
- **PR `#514` (`f6560931`):** port `#499` (Windows Git sh and PATH resolution) -> `main`
- **PR `#528` (`f9af0fa2`):** port `#524` (bare-CR and `has_cr_in_index` EOL parity) -> `main`
- **PR `#531` (`5a0d9b3e`):** port `#529` (POSIX worktree pointers, clean remove, check-ignore quoting) -> `main`

## Accepted Residuals

- **`F-R6-001` (`P3`, Docker & Host):** bare `arks lease inspect` retains G18 concurrency-gate catalog notes asserted by `verify/gates/g018-concurrency-issue-compare/tests/issue_compare.rs`.
- **`F-R7-002` (`P3`, Host Advisory only):** Windows `status --porcelain` measured `130.02 ms` vs stock `git` `73.02 ms` (`1.78x`, `authoritative=false`); Authoritative Docker Clean-Room measured `11.00 ms` vs `110.42 ms` (`0.10x`).
