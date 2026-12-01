# Cycle 4 (Pack C: R12–R13) Before / After Convergence Receipt

- **Baseline evidence:** `.spec/evidence/20261201161238-v1-dogfood-cycle-4-baseline/` (`v1.3.4` @ `87d5db83`)
- **Convergence evidence:** `.spec/evidence/20261201162947-v1-dogfood-cycle-4-convergence/` (`v1.0` @ `02a1760d`)
- **Plan:** `plan:root/20261201155500`

## Summary Comparison

| Metric | Baseline (`87d5db83`) | Convergence (`02a1760d`) | Delta |
|--------|-----------------------|--------------------------|-------|
| Docker Clean-Room (`R1`–`R13`) | `184/186` | `185/186` | `+1` |
| Host Advisory (`R1`–`R13` + live GitHub probe) | `185/187` | `186/187` | `+1` |
| `R12` (SSH Signing, In-Process SSH Transport, `arks daemon`) | `15/16` | `16/16` | `+1` (**PASS**) |
| `R13` (Self-Hosted `arks serve` & `arks hub` E2E) | `16/16` | `16/16` | `0` (**PASS**) |
| `P0` / `P1` / `P2` / `P3` | `0 / 1 / 0 / 1` | `0 / 0 / 0 / 1` | **`P1: 1 -> 0`** |
| `fallback_used` | `0` | `0` | `0` |
| Post-write `git fsck --full --strict` failures | `0/19` | `0/19` | `0` |
| Docker CLI UX & Zero-Kinetic (`verify-v1-cli-ux-docker.py`) | — | `6/6 PASS` | **PASS** |
| Workspace crates / Zero Kinetic | `18` / clean | `18` / clean | unchanged |
| `public-surface-drift-check.py --strict` | — | `0` errors / `0` warnings | **PASS** |
| Symmetry CSVs (`verify/matrices/*.csv`) | — | `Missing=0`, `Partial=0` | **PASS** |
| Live `api.osv.dev` (`Cargo.lock`) | `0/140` CVEs | `0/140` CVEs | **PASS** |
| `cargo package --workspace --no-verify` | `18/18` | `18/18` | **PASS** |

## Root-Cause Fixes Landed (`port/all-active`)

1. **`F-R12-002` (`P1`, `L-cli`) — PR #433:** Wired `--show-signature` / `--no-show-signature` and `log.showSignature` config across `arks log` and `arks show` (`crates/arks/src/cmd/log_cmd.rs`) backed by `verify_commit_for_display()` (`crates/arks/src/cmd/sign.rs`). Verified commit signatures print right after `commit <oid>` (matching `git-log(1)`/`git-show(1)`), unsigned commits stay clean, and invalid/unconfigured signatures display inline diagnostics without aborting traversal. Regression test added in `crates/arks/tests/dogfood_core_remote_cli.rs`.
2. **`F-R6-001` (`P3`, accepted residual):** Bare `arks lease inspect` retains G18 concurrency-gate catalog notes asserted by `verify/gates/g018-concurrency-issue-compare/tests/issue_compare.rs`.
