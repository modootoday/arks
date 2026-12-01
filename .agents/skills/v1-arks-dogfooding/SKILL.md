---
name: v1-arks-dogfooding
description: 'Use when maintaining the v1.0 GA LTS branch using arks itself: run arks-maint.sh sweep/gate/exec/hub/release-check, execute the R1-R17 dogfooding harness (--pack core|pack-a|pack-b|pack-c|pack-d|pack-e|all; host advisory or Docker clean-room), capture zero-silent-fallback JSONL telemetry, and triage P0-P3 friction into atomic port/all-active fix PRs.'
---
# `v1.0` `arks` Dogfooding Maintenance Routine

Normative SoT: `.spec/sot/v1-dogfooding-maintenance-routine.sot.md`.
Governance rules: `96-agy-parallel-governance`, `28-evidence-honesty`, `30-cli-surface-no-git-gh-spawn`, `05-english-only`.

## When to use

- Running day-to-day `v1.0` maintenance (`sweep`, branch/commit/diff, `gate`) through `arks` itself.
- Measuring real-world `arks` CLI, patch/merge/history (Pack A `R8`–`R9`), scale/storage/LFS (Pack B `R10`–`R11`), signing/SSH/daemon/self-hosted server & forge E2E (Pack C `R12`–`R13`), multi-session concurrency/worktrees/leases/locks & IDE drop-in/edge paths (Pack D `R14`–`R15`), power-user config `includeIf`/`.gitignore`/interactive `rebase --autosquash`/hooks/stash/webhook ops (Pack E `R16`–`R17`), remote, `arks hub`, `shim`, `doctor`, and `lease` friction on `modootoday/arks`.
- Reproducing and verifying `P0`–`P3` fixes before batching into `CHANGELOG.md [Unreleased]` or cutting a `1.x` maintenance release.

## Commands

```bash
# 1. Step 0 multi-line sweep using arks for VCS and forge calls
bash scripts/arks-maint.sh sweep

# 2. Execute day-to-day Git commands through arks (logged to .spec.local/dogfood/routine.jsonl)
bash scripts/arks-maint.sh exec checkout -b agy/fix/<slug> origin/v1.0
bash scripts/arks-maint.sh exec status -sb
bash scripts/arks-maint.sh exec add <paths>
bash scripts/arks-maint.sh exec commit -m "fix(<scope>): <subject>"
bash scripts/arks-maint.sh fsck   # external stock-git integrity oracle

# 3. Portable pre-push gate executed via arks
bash scripts/arks-maint.sh gate --base origin/v1.0

# 4. Full R1-R17 empirical measurement suite (host advisory; --pack core|pack-a|pack-b|pack-c|pack-d|pack-e|all)
bash scripts/arks-maint.sh dogfood --pack all --wave routine --venue host-advisory --out-dir .spec.local/dogfood/latest

# 5. Pre-tag release cadence, product-value, and CHANGELOG readiness gate
bash scripts/arks-maint.sh release-check --tag v1.3.x --release-class scheduled
```

## Hard rules

1. **Zero silent fallback:** if `arks` fails on a command, log the exact exit code, `argv`, and `stderr` in `.spec.local/dogfood/` and file/fix the root cause — never silently mask it behind stock `git` or `gh`.
2. **Product boundary (Rule 30):** never spawn stock `git` or `gh` from Rust crates under `crates/`. Stock `git fsck --full --strict` and side-by-side comparisons belong strictly in the external harness (`verify/scripts/`, `scripts/`).
3. **Pure `1.x` scope (`S-v1`):** keep `18` workspace crates and zero `v2.0` Kinetic infrastructure on `v1.0`.
4. **Port policy:** label shared `crates/` bugfix PRs `port/all-active` (or `port/v2.0`) with atomic commits separate from `v1.0`-only routine/evidence PRs (`port/none` + `Port-Waiver`).
5. **Honesty:** host runs are `advisory`; only Docker clean-room runs produce `authoritative` convergence receipts under `.spec/evidence/`.
6. **Batching & release cadence (`BATCH_UNRELEASED` default):** dogfooding cycles accumulate verified fixes under `CHANGELOG.md [Unreleased]` and MUST NOT automatically cut a `v*` release tag per pack. Cutting a public patch release requires passing `scripts/release-cadence-check.py` (minimum 7-day cooldown + user-visible product code changes, or explicit `expedited` class for CVE/P0/severe-regression / `owner-override`) and post-release `main` ledger sync (`scripts/sync-release-to-main.py` / `release-main-sync.yml`).
