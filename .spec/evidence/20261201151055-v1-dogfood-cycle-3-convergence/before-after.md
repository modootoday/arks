# Cycle 3 (Pack B: R10–R11) Before / After Convergence Receipt

- **Baseline evidence:** `.spec/evidence/20261201144021-v1-dogfood-cycle-3-baseline/` (`v1.3.3` @ `74ee3f2a`)
- **Convergence evidence:** `.spec/evidence/20261201151055-v1-dogfood-cycle-3-convergence/` (`v1.0` @ `e09ac66a`)
- **Plan:** `plan:root/20261201142500`

## Summary Comparison

| Metric | Baseline (`74ee3f2a`) | Convergence (`e09ac66a`) | Delta |
|--------|-----------------------|--------------------------|-------|
| Docker Clean-Room (`R1`–`R11`) | `150/154` | `153/154` | `+3` |
| Host Advisory (`R1`–`R11` + live GitHub probe) | `151/155` | `154/155` | `+3` |
| `R10` (Submodules, Sparse-Checkout, Partial Clone, LFS) | `14/17` | `17/17` | `+3` (**PASS**) |
| `R11` (Reftable, SHA-256, Repack, Commit-Graph, MIDX, GC) | `16/16` | `16/16` | `0` (**PASS**) |
| `P0` / `P1` / `P2` / `P3` | `0 / 3 / 0 / 1` | `0 / 0 / 0 / 1` | **`P1: 3 -> 0`** |
| `fallback_used` | `0` | `0` | `0` |
| Post-write `git fsck --full --strict` failures | `0/13` | `0/13` | `0` |
| Docker CLI UX & Zero-Kinetic (`verify-v1-cli-ux-docker.py`) | — | `6/6 PASS` | **PASS** |
| Workspace crates / Zero Kinetic | `18` / clean | `18` / clean | unchanged |
| `public-surface-drift-check.py --strict` | — | `0` errors / `0` warnings | **PASS** |
| Symmetry CSVs (`verify/matrices/*.csv`) | — | `Missing=0`, `Partial=0` | **PASS** |
| Live `api.osv.dev` (`Cargo.lock`) | `0/140` CVEs | `0/140` CVEs | **PASS** |
| `cargo package --workspace --no-verify` | `18/18` | `18/18` | **PASS** |

## Root-Cause Fixes Landed (`port/all-active`)

1. **`F-R10-002` (`P1`, `L-cli`) — PR #412:** `arks sparse-checkout init` (`crates/arks/src/cmd/sparse_checkout.rs`) now immediately applies sparsity patterns (`/*` / `!/*/` or preserved existing rules) to the index (`CE_SKIP_WORKTREE`, index v3) and working tree while protecting dirty local edits and skipping index creation on unborn empty repos. Regression test added in `crates/arks/tests/dogfood_core_remote_cli.rs`.
2. **`F-R10-003` & `F-R10-004` (`P1`, `L-serve`) — PR #415:** `arks-server` (`crates/arks-server/src/{walk.rs,upload.rs,v2.rs}`) now honors `uploadpack.allowFilter` across Protocol v0/v1 (`filter` cap) and Protocol v2 (`fetch=ofs-delta filter`), implements `ObjectFilter` (`blob:none`, `tree:<depth>`, `blob:limit=<n>[k|m|g]`) matching `git-rev-list(1)` boundaries while keeping directly wanted tips and skipping unfiltered pack reuse, and fails closed when disabled or given unrecognized specs.
3. **Hidden Partial-Clone Config Gap (`L-remote`) — PR #417:** `arks-remote` (`crates/arks-remote/src/{config.rs,fetch.rs}`) now persists Git-standard `remote.<name>.promisor = true` and `remote.<name>.partialclonefilter = <spec>` alongside `core.repositoryformatversion = 1` and `extensions.partialClone = <name>`, with case-sensitive Git subsection matching.
4. **`F-R6-001` (`P3`, accepted residual):** Bare `arks lease inspect` retains G18 concurrency-gate catalog notes asserted by `verify/gates/g018-concurrency-issue-compare/tests/issue_compare.rs`.
