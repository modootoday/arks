---
type: sot
title: "v1.7.0 CLI Exhaustive Compatibility: Global Options, Symlink Staging, Porcelain Purity, Unborn HEAD, Subcommand Help, and 1:1 Stock-Git Oracle Suite"
status: Verified (Docker)
version: 1.7.0
created: 2026-11-29
updated: 2026-11-29
---

# v1.7.0 CLI Exhaustive Compatibility & 1:1 Stock-Git Oracle Suite

## Context & Measured Baseline (Main `a2621c3`, 1:1 Probe vs Stock `git 2.39.5`)

A deep 1:1 cross-probe of the `arks` binary against stock `git 2.39.5` and a full coverage audit of all 185 `Verified` commands in `verify/matrices/cli-git-help-matrix.csv` identified 6 concrete P0/P1 CLI compatibility and test-coverage gaps:

1. **X1 (P0) — Symlink staging corruption in `arks add` (`crates/arks/src/cmd/core.rs`):**
   - `cmd_add` checked `abs.is_file()` and `fs::metadata(&abs)` (following symlinks) instead of `fs::symlink_metadata(&abs)` and `fs::read_link(&abs)`.
   - Result: `arks add .` staged symlinks (`link.sh -> run.sh`) as regular files (`100755` with target contents) instead of Git symlink blobs (`120000` with link-target path bytes), causing immediate `T` (typechange) and `diff-index :100755 120000` mismatch against stock `git`.
2. **X2 (P0) — Machine-readable `status` output polluted by human overlap banners (`crates/arks/src/factory/overlap.rs`):**
   - `PeerMode::from_args` only recognized exact `"--porcelain"`, missing `"--porcelain=v1"`, `"--porcelain=v2"`, `"--short"`, `"-s"`, and `"-z"`.
   - Result: `arks status --porcelain=v2` and `arks status --short` prefixed `=== Git (status) ===` and appended `=== Forge (status) ===`, breaking IDE/CI/script parsers.
3. **X3 (P0) — Missing standard `git(1) §OPTIONS` global options and `GIT_DIR`/`GIT_WORK_TREE` wiring (`crates/arks/src/factory/registry.rs`, `crates/arks/src/util.rs`):**
   - Missing: `--git-dir[=]<path>`, `--work-tree[=]<path>`, `--bare`, `-v`, `--exec-path[=<path>]`, `--html-path`, `--man-path`, `--info-path`, `--literal-pathspecs`, `--glob-pathspecs`, `--noglob-pathspecs`, `--icase-pathspecs`, `--no-replace-objects`, `--namespace[=]<ns>`, `--config-env[=]<k>=<env>`, attached `-C<path>` / `-c<k>=<v>`, and `--version`/`--help` following global options (e.g. `arks -C /tmp --version`).
   - `open_repo()` / `work_tree()` in `crates/arks/src/util.rs` did not honor `GIT_DIR` and `GIT_WORK_TREE` environment overrides.
4. **X4 (P0) — Unborn HEAD edge parity (`crates/arks/src/cmd/branch.rs`, `crates/arks/src/cmd/log_cmd.rs`):**
   - `arks checkout -b <branch>` / `arks switch -c <branch>` on an unborn HEAD failed (`rc=1`) instead of pointing `HEAD` to `refs/heads/<branch>` (`rc=0`, matching stock `git`).
   - `arks log` on an unborn HEAD exited `0` silently instead of failing with `rc=128` (`fatal: your current branch '<branch>' does not have any commits yet`, matching stock `git`).
5. **X5 (P1) — Subcommand `--help`/`-h` and `arks help <subcommand>` (`crates/arks/src/factory/registry.rs`):**
   - `<cmd> --help` / `<cmd> -h` failed with exit `1`/`128`/`129` across `commit`, `status`, `diff`, `log`, `branch`, `checkout`, `push`, `pull`, `rebase`, `stash`, etc.
   - `arks help <cmd>` ignored `<cmd>` and printed top-level help.
6. **X6 (P1) — Exhaustive 1:1 Stock-Git CLI Oracle Test Suite (`crates/arks/tests/cli_exhaustive_oracle.rs`) + Docker Clean-Room Gate (`verify/scripts/run-v170-cli-exhaustive-oracle-cleanroom.sh`):**
   - 83 of 185 `Verified` commands lacked integration tests in `crates/arks/tests/` (43 absent from both `crates/arks/tests/` and `verify/`).
   - Add a comprehensive 1:1 stock-Git oracle integration test suite covering global options, `--help`/`-h`/`help <cmd>`, 3-personality isolation + porcelain purity, symlinks/chmod/spaces/subdirs, unborn HEAD & merge-conflict state machine, and pipe/stdin plumbing (`hash-object --stdin`, `mktree`, `mktag`, `commit-tree`, `update-ref --stdin`, `cat-file --batch`, `check-ignore --stdin`, `check-attr`, `check-mailmap`, `diff-index`, `interpret-trailers`, `mailinfo`, `mailsplit`, `merge-file`, `patch-id`, `rerere`, `show-branch`, `show-index`, `stripspace`, `annotate`, `for-each-ref`, `count-objects`, `describe`, `rev-list`, `ls-tree`, `fsck --full --strict`).

## Normative Requirements

### X1 — Symlink-Faithful Staging in `arks add`
- `cmd_add` and `stage_blob_entry` MUST use `fs::symlink_metadata(&abs)` for file classification and stat checks.
- When `meta.file_type().is_symlink()`, `stage_blob_entry` MUST hash the raw link target bytes from `fs::read_link(&abs)` and record index mode `0o120000` (never following the symlink or reading target file content, and supporting broken symlinks identically to stock `git`).
- `git fsck --full --strict`, `git ls-tree HEAD`, `git diff-index HEAD`, and `git status --short` MUST match stock `git` byte-for-byte after `arks add` + `arks commit`.

### X2 — Pure Machine-Readable Output on Overlap Leaves
- `PeerMode::from_args` MUST select `PeerMode::GitOnly` whenever any argument matches `--porcelain`, `--porcelain=*`, `--short`, `-s`, or `-z` (unless `--forge-only` was explicitly requested).
- No `=== Git (...) ===` or `=== Forge (...) ===` banners may be emitted on machine-readable `status` invocations.

### X3 — Complete `git(1) §OPTIONS` Global Options & `GIT_DIR`/`GIT_WORK_TREE`
- `dispatch_argv` MUST parse all standard `git(1)` global options (`-C`, `-c`, `--git-dir`, `--work-tree`, `--bare`, `-v`, `--version`, `--help`, `-h`, `--exec-path`, `--html-path`, `--man-path`, `--info-path`, `--literal-pathspecs`, `--glob-pathspecs`, `--noglob-pathspecs`, `--icase-pathspecs`, `--no-replace-objects`, `--namespace`, `--config-env`, `--no-pager`, `-P`, `-p`, `--paginate`, `--no-optional-locks`) in any order, including `--version`/`--help` appearing after other global options.
- `open_repo()` MUST honor `GIT_DIR` when set (opening that repository directly), and `work_tree()` MUST honor `GIT_WORK_TREE` when set.

### X4 — Unborn HEAD Parity (`checkout -b` / `switch -c` / `log`)
- When `HEAD` is unborn and no explicit `<start-point>` is given, `checkout -b <name>` and `switch -c <name>` MUST update `HEAD` to `ref: refs/heads/<name>` and exit `0` with `Switched to a new branch '<name>'`.
- When `HEAD` is unborn and no explicit revision argument is given, `arks log` MUST exit `128` with `fatal: your current branch '<branch>' does not have any commits yet`.

### X5 — Subcommand `--help` / `-h` and `arks help <cmd>`
- `arks help <cmd>` and `<cmd> --help` / `<cmd> -h` (excluding `-h` on `grep` where `-h` means `--no-filename`) MUST print concise, accurate usage/help output and exit `0` across all supported Git subcommands.

### X6 — Exhaustive 1:1 Oracle Suite & Authoritative Docker Clean-Room Gate
- `crates/arks/tests/cli_exhaustive_oracle.rs` MUST verify X1–X5 plus pipe/stdin plumbing and conflict/subdir/symlink/unborn workflows directly against stock `git` (and pass on Ubuntu, macOS, and Windows).
- `verify/scripts/run-v170-cli-exhaustive-oracle-cleanroom.sh` MUST run inside `arks-verify-m1:0.1.0`, verify all X1–X6 checks + supply-chain invariants (`zero_gix`, `zero_celir`, `zero_external_cdn`), emit `.spec/evidence/20261129075000-v1-7-0-cli-exhaustive-oracle/receipt.json`, wire into `.github/workflows/nightly-cleanroom.yml`, and promote this SoT to `Verified (Docker)`.
