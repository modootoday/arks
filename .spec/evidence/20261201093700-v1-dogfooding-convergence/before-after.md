# v1.0 Dogfooding Maintenance Routine — Before vs. After Convergence Report

- **Target branch:** `v1.0` (`1.x` GA LTS, feature-frozen, `18` workspace crates, zero `v2.0` Kinetic)
- **Baseline evidence:** `.spec/evidence/20261201083500-v1-dogfooding-baseline/` (`HEAD` `ef15a5e9`, `arks version 1.3.1`)
- **Convergence evidence:** `.spec/evidence/20261201093700-v1-dogfooding-convergence/` (`HEAD` `de0e5aa4`, `arks version 1.3.1`)
- **Governing spec & plan:** `sot:root/v1-dogfooding-maintenance-routine`, `plan:root/20261201081500`

## 1. Suite & Friction Convergence

### Authoritative Docker Clean-Room (`arks-stress:local`, Git `2.43.0`, `--skip-github-probe`)

| Metric / Suite | Wave 2 Baseline (`ef15a5e9`) | Wave 4 Convergence (`de0e5aa4`) | Delta |
|----------------|------------------------------|----------------------------------|-------|
| `R1` (Step 0 sweep & read) | `8/8` | **`8/8`** | `0` |
| `R2` (Branch, commit & D4 `gate`) | `14/18` | **`18/18`** | `+4` |
| `R3` (Rebase, cherry-pick, stash, worktree) | `15/19` | **`19/19`** | `+4` |
| `R4` (Smart HTTP, Basic Auth, `insteadOf`, `extraHeader`) | `9/12` | **`12/12`** | `+3` |
| `R5` (`arks hub` / `gh` personality & D4 `sweep`) | `7/11` | **`11/11`** | `+4` |
| `R6` (`shim`, `doctor`, `lease` ergonomics) | `10/13` | **`12/13`** | `+2` |
| `R7` (Real-repo perf & RSS profile) | `6/8` | **`8/8`** | `+2` |
| **Total checks passed** | `69/89` (`77.5%`) | **`88/89` (`98.9%`)** | **`+19`** |
| **Commands recorded** | `94` | `93` | `-1` |
| **Silent fallbacks (`fallback_used`)** | `0` | **`0`** | `0` |
| **Post-write `git fsck --full --strict` failures** | `0/4` | **`0/4`** | `0` |
| **`P0` (Critical)** | `0` | **`0`** | `0` |
| **`P1` (Routine-blocking)** | `13` | **`0`** | **`-13` (100% resolved)** |
| **`P2` (Parity / ergonomics gap)** | `6` | **`0`** | **`-6` (100% resolved)** |
| **`P3` (Minor UX friction)** | `1` | `1` | `0` (intentional G18 gate preservation; see §4) |

### Host Real-Repository Advisory (`git 2.56.1`, live read-only `api.github.com` probe enabled)

| Metric / Suite | Wave 2 Baseline (`ef15a5e9`) | Wave 4 Convergence (`de0e5aa4`) | Delta |
|----------------|------------------------------|----------------------------------|-------|
| `R1`–`R4`, `R7` | `52/65` | **`65/65`** | `+13` |
| `R5` (local forge + D4 `sweep` + live GitHub probe) | `7/12` | **`12/12`** | `+5` |
| `R6` (`shim`, `doctor`, `lease` ergonomics) | `10/13` | **`12/13`** | `+2` |
| **Total checks passed** | `69/90` (`76.7%`) | **`89/90` (`98.9%`)** | **`+20`** |
| **Commands recorded / fallbacks / fsck failures** | `95` / `0` / `0/4` | **`94` / `0` / `0/4`** | `0` fallbacks, `0` fsck errors |
| **Friction (`P0` / `P1` / `P2` / `P3`)** | `0` / `13` / `7` / `1` | **`0` / `0` / `0` / `1`** | **`-13 P1`, `-7 P2`** |

## 2. Root-Cause Fixes Landed on `v1.0`

| Wave / Track | PR | Merge Commit | Label | Resolved Findings | Summary |
|--------------|----|--------------|-------|-------------------|---------|
| Wave 0 (`L-gov`) | `#360` | `586f130a` | `port/none` | — | Normative SoT (`sot:root/v1-dogfooding-maintenance-routine`) and active plan (`plan:root/20261201081500`). |
| Wave 1 (`L-verify`) | `#362` | `ef15a5e9` | `port/none` | — | Engine injection in `agy-governance-check.py`, `run-v1-dogfood-routine.py` (`R1`–`R7`), `scripts/arks-maint.sh`, and `v1-arks-dogfooding` skill. |
| Wave 2 (`L-verify`) | `#363` | `747a6766` | `port/none` | — | Unaltered Docker clean-room (`authoritative`) and host (`advisory`) baseline friction ledgers. |
| Wave 3 Track A (`L-core`) | `#364` | `208411ce` | `port/all-active` | `F-R2-001..004`, `F-R3-005..008`, `F-R4-009..011`, `F-R7-019..020` | `.git/shallow` boundary graft support across `arks-repo` and `arks` (`rev-list`, 3-dot `diff`, `rebase`, `cherry-pick`, `blame`, `show`, `merge`, `pull`); Smart HTTP explicit `[+]<src>:<dst>` refspecs; `url.<base>.insteadOf`, `http.<url>.extraHeader`, and URL-scoped `[credential "<url>"]` subsection preservation. |
| Wave 3 Track B (`L-hub`) | `#367` | `200c3c6c` | `port/all-active` | `F-R5-012..016` | `GH_TOKEN`/`GITHUB_TOKEN` fallbacks; in-process `remote.origin.url` repo auto-detection and `github.com`/`GH_HOST` API auto-routing; local forge `/actions/runs` & `/actions/workflows` routes with legacy DB compatibility; `gh` camelCase `run list/view --json` projection and `pr list` `per_page`/`merged_at` parity. |
| Wave 3 Track C (`L-cli`) | `#370` | `de0e5aa4` | `port/all-active` | `F-R6-016..017` (host `017..018`) | `arks shim --only <git|gh|both>` + `PATH` precedence status; `arks doctor --json` `shims` & credential-redacted `remote` readiness objects; concise `arks lease list` & targeted `arks lease inspect <id>` without G18 catalog noise. |

## 3. R7 Real-Repository Performance & Memory Comparison

### Authoritative Docker Clean-Room (3-repeat median, `arks-stress:local`, Git `2.43.0`)

| Workload | Baseline `arks` (ms / rc) | Convergence `arks` (ms / rc) | Convergence `git` (ms) | Ratio (`arks`/`git`) | RSS (`arks` / `git` kB) |
|----------|---------------------------|------------------------------|------------------------|----------------------|-------------------------|
| `status --porcelain` | `28.75` (`0`) | **`27.16`** (`0`) | `48.00` | **`0.57x`** | `25472` / `25472` |
| `diff HEAD~5..HEAD --stat` | `35.58` (`0`) | **`27.29`** (`0`) | `21.23` | `1.29x` | `25472` / `25472` |
| `log -n 50 --oneline` | `7.08` (`0`) | `7.20` (`0`) | `4.99` | `1.44x` | `25472` / `25472` |
| `grep -n RefUpdateGate` | `52.49` (`0`) | `60.97` (`0`) | `39.20` | `1.56x` | `25472` / `25472` |
| `blame Cargo.toml` | `9.48` (`1` FAIL) | **`11.53`** (`0` PASS) | `11.58` | **`1.00x`** | `25472` / `25472` |
| `rev-list --count HEAD` | `9.29` (`1` FAIL) | **`9.54`** (`0` PASS) | `9.54` | **`1.00x`** | `25472` / `25472` |
| `diff-tree -r HEAD` | `5.02` (`0`) | `5.07` (`0`) | `5.05` | `1.00x` | `25472` / `25472` |
| `show origin/main:.github/release-lines.json` | `2.49` (`0`) | `4.98` (`0`) | `5.24` | **`0.95x`** | `25472` / `25472` |

## 4. Non-Regression Integrity Gates (Wave 4 @ `de0e5aa4`)

| Gate | Venue | Result |
|------|-------|--------|
| Docker CLI UX, 7-layer `CommandFactory` SSOT & Zero-Kinetic (`verify-v1-cli-ux-docker.py`) | Docker clean-room (`arks-stress:local`) | **PASS** (`6/6` checks, receipt `cli-ux-docker-receipt.json`) |
| Workspace crate & Zero-Kinetic boundary (`Cargo.toml`) | Host | **PASS** (`18/18` crates, `0` Kinetic/revset/vfs crates, `18/18` tarballs packaged via `cargo package --workspace --no-verify`) |
| Symmetry matrices (`cli-git-help-matrix.csv`, `daemon-git-arks-e2e-matrix.csv`) | Host | **PASS** (CLI `195` rows: `Missing=0, Partial=0`; daemon `39` rows: `Missing=0`) |
| Public surface drift (`public-surface-drift-check.py --strict`) | Host | **PASS** (`32` docs pages, `0` hard errors, `0` warnings) |
| Live OSV.dev vulnerability audit (`Cargo.lock`) | Host (live `api.osv.dev`) | **PASS** (`140` crates.io packages scanned, `0` CVEs) |
| Live `scripts/arks-maint.sh sweep --no-fetch` against `modootoday/arks` | Host (advisory) | **PASS** (`0` fallbacks, `arks` driving both `vcs` and `forge`) |

## 5. Honest Residual Accounting

- **`P0=0`, `P1=0`, `P2=0`:** All routine-blocking and parity findings discovered in Wave 2 are resolved and regression-tested.
- **`P3=1` (`F-R6-001` — bare `arks lease inspect` retains G18 catalog notes):** Bare `arks lease inspect` (no arguments) intentionally retains its historical `G18` scenario catalog lines (`AGENT-004`, etc.) so `verify/gates/g018-concurrency-issue-compare` does not regress, while the stale `shared-index N-way OUT` note was cleaned and user-facing `arks lease list` and targeted `arks lease inspect <resource_id>` now emit concise output with zero internal jargon.
- **Note on `Cargo.lock` yanked crate warning:** `cargo package` noted `sha2 v0.11.2` is yanked on crates.io (`0` OSV CVEs); updating `Cargo.lock` belongs in a dedicated dependency hygiene commit when preparing `v1.3.2` (A2 release gate).
