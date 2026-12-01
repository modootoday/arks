---
id: sot:root/v1-dogfooding-maintenance-routine
title: v1.0 dogfooding maintenance routine — real-world arks self-use and empirical friction measurement
status: active
created: 2026-12-01T08:15:00Z
updated: 2026-12-01T20:20:00Z
tags: [v1, maintenance, dogfooding, telemetry, verification, cli, hub, shim, doctor, lease, release-cadence, pack-e]
verify: manual
rel:
  depends_on:
    - sot:root/cloud-agent-dropin
    - sot:root/arks-cli-personality-factory
    - sot:root/arks-hub-cli-surface
    - sot:root/arks-lease
    - sot:root/agy-automated-development
    - sot:root/autonomous-operation
    - sot:root/product-verification-clean-room
    - sot:root/external-distribution-and-registry-publishing
  governs:
    - verify/scripts/agy-governance-check.py
    - verify/scripts
    - scripts
    - .agents/skills
---

# `v1.0` dogfooding maintenance routine

Version **0.4.0** (SoT edit counter only — not a product or crate release).

This SoT defines the normative **dogfooding maintenance routine layer** for the feature-frozen
`v1.0` (`1.x` GA LTS) branch of `modootoday/arks`. Its goal is to put `arks` itself (`git`,
`gh`, and `arks` personalities plus `arks lease`, `arks shim`, and `arks doctor`) into actual
daily `v1.0` repository maintenance, capture every real-world defect and friction point without
silent fallback, and drive empirical root-cause fixes on `v1.0` (with shared fixes ported via
central multi-line control-plane labels).

## 1. Scope and hard boundaries

1. **Pure `1.x` domain:** applies strictly to the `18` workspace crates on `v1.0` (Git-compat
   CLI, `arks daemon`, `arks hub`, `arks serve`, `arks agent`, v1 durable `arks lease`, and ops
   `shim`/`doctor`/`completion`/`help`/`migrate`). Zero `v2.0` Kinetic infrastructure or
   `.git/arks/` v2 layout changes are permitted on `v1.0`.
2. **Product subprocess boundary (Rule 30):** Rust product crates MUST NEVER spawn stock `git`
   or `gh`. Only the external routine harness and verification scripts under `verify/scripts/`
   and `scripts/` may invoke stock `git` (for example `git fsck --full --strict` or side-by-side
   oracle comparison) or stock `gh` as an independent reference oracle.
3. **Zero silent fallback:** when the routine executes a step through `arks`, any failure, exit
   mismatch, stdout/stderr divergence, or fallback MUST be recorded explicitly in the structured
   JSONL telemetry log (`fallback_used: true` or `status: "fail"`). Silent fallback is a
   governance violation.
4. **Evidence honesty:** host repository runs are labelled **advisory**; only isolated Docker
   clean-room runs per [[sot:root/product-verification-clean-room]] produce **authoritative**
   convergence receipts.

## 2. Primary sources

- Git CLI & global options — https://git-scm.com/docs/git
- Git config precedence, `url.<base>.insteadOf`, HTTP/TLS — https://git-scm.com/docs/git-config
- Git `diff` symmetric range (`A...B`), `rev-list`, `diff-tree`, `show`, `fsck` —
  https://git-scm.com/docs/git-diff , https://git-scm.com/docs/git-rev-list ,
  https://git-scm.com/docs/git-diff-tree , https://git-scm.com/docs/git-show ,
  https://git-scm.com/docs/git-fsck
- Git refspecs, `fetch`, `push --force-with-lease`, `rebase`, `worktree`, `stash` —
  https://git-scm.com/docs/git-fetch , https://git-scm.com/docs/git-push ,
  https://git-scm.com/docs/git-rebase , https://git-scm.com/docs/git-worktree ,
  https://git-scm.com/docs/git-stash
- Git advanced porcelain & patch/history (`merge`, `rerere`, `format-patch`, `am`, `apply`,
  `cherry-pick`, `switch`, `restore`, `bisect`, `bundle`, `archive`, `notes`, `log`, `clean`) —
  https://git-scm.com/docs/git-merge , https://git-scm.com/docs/git-rerere ,
  https://git-scm.com/docs/git-format-patch , https://git-scm.com/docs/git-am ,
  https://git-scm.com/docs/git-apply , https://git-scm.com/docs/git-cherry-pick ,
  https://git-scm.com/docs/git-switch , https://git-scm.com/docs/git-restore ,
  https://git-scm.com/docs/git-bisect , https://git-scm.com/docs/git-bundle ,
  https://git-scm.com/docs/git-archive , https://git-scm.com/docs/git-notes ,
  https://git-scm.com/docs/git-log , https://git-scm.com/docs/git-clean
- GitHub CLI (`gh`) command & JSON/jq conventions — https://cli.github.com/manual/

## 3. Four dogfooding routine levels (`D1`–`D4`)

| Level | Name | Real maintenance operations routed through `arks` | Oracle / invariant |
|-------|------|---------------------------------------------------|--------------------|
| **D1** | Read & Inspect | `fetch +refs/heads/<line>:refs/remotes/origin/<line>`, `ls-remote --heads origin`, `show <ref>:<path>`, `rev-parse`, `status --porcelain`, `diff --stat`, `log --oneline`, `doctor --json` | Side-by-side stdout & exit comparison against stock `git` |
| **D2** | Local Write & Hygiene | `checkout -b agy/...`, `add`, `commit` (`GIT_AUTHOR_*`/`GIT_COMMITTER_*`), `diff --name-only <base>...HEAD`, `rev-list --merges`, `show -s --format=...`, `diff-tree --no-commit-id --name-only -r`, `rebase` (incl. conflict continue/abort), `cherry-pick`, `stash`, `worktree`, `reset`, `reflog`, `arks lease grant|inspect|expire`, plus extended Pack A–D porcelain/patch/history writes | Post-write stock `git fsck --full --strict` = `0` errors; expected ref/tree/index state match |
| **D3** | Remote & Forge Ops | Smart HTTP `clone`/`fetch`/`pull --ff-only`/`push -u`/`push --force-with-lease`/tag push against local `arks serve` mirror (plus proxy/CA/`url.<base>.insteadOf`/`http.extraHeader` checks); `arks hub` (`gh` personality) `pr`/`issue`/`run`/`api` (`--json`, `--jq`, `--paginate`, `--state`, `--base`, `--limit`) against local `arks serve` forge and read-only GitHub API probe | Remote refs/objects match; `fsck` clean; JSON contract valid; zero secret leakage |
| **D4** | Full Maintenance Gate | `verify/scripts/agy-governance-check.py` `sweep` and `gate` executed with `--vcs-bin <arks>` (`ARKS_PERSONALITY=git`) and `--forge-bin <arks>` (`ARKS_PERSONALITY=gh`) plus `--dogfood-log <jsonl>` | Exit `0` on clean repository state with `fallback_used = 0` |

## 4. Empirical scenario suites (`R1`–`R7` core regression + expandable Packs A–D)

The routine harness executes reproducible scenario groups on isolated clones/worktrees of the
real `modootoday/arks` repository (never mutating the working checkout's `.git` without
isolation). `R1`–`R7` remain mandatory regression suites on every cycle; subsequent cycles
incrementally expand coverage through Scenario Packs A–D:

### 4a. Core regression suites (`R1`–`R7`, Cycle 1 — converged in `v1.3.2`)

- **R1 — Step 0 Multi-Line Sweep & Inspection:** active-line refspec fetch, `ls-remote`,
  `show origin/main:.github/release-lines.json`, `rev-parse`, `status --porcelain`, `doctor --json`.
- **R2 — Branch, Edit, Commit & H1–H7 Governance Gate:** task branch creation, staging,
  3-dot symmetric `diff --name-only <base>...HEAD`, `diff --stat`, owner-identity commit,
  `rev-list --merges`, `show -s --format=...`, `diff-tree`, `agy-governance-check.py gate`,
  and `git fsck --full --strict`.
- **R3 — Rebase, Conflict, Cherry-Pick, Stash, Worktree & Recovery:** clean rebase, conflict
  `--abort` and resolution `--continue`, `cherry-pick`, `stash push/pop`, `worktree add/list/remove`,
  `reset --soft/--hard`, `reflog`.
- **R4 — Remote Sync, Proxy/CA, Auth & URL Rewrites:** local `arks serve` mirror round-trip
  (`clone`, `fetch`, `pull --ff-only`, `push -u`, `push --force-with-lease`, tag push),
  `url.<base>.insteadOf`, `http.extraHeader`, and TLS/askpass checks.
- **R5 — `arks hub` (`gh` Personality) Governance & PR Operations:** `pr list/view/create/diff/checks`,
  `issue list`, `run list`, `api --paginate`, `--json`/`--jq`, remote `origin` `owner/repo`
  auto-detection, `GH_TOKEN`/`GITHUB_TOKEN`/`ARKS_HUB_TOKEN` auth precedence, and endpoint routing
  (local `arks serve` + read-only GitHub API).
- **R6 — `arks shim`, `arks doctor` & `arks lease` Ergonomics:** isolated shim `install`/`status`/`uninstall`,
  selective shim options, `PATH` precedence diagnostics, and durable resource lease lifecycle
  (`grant`/`inspect`/`expire`) for lane/hot-file coordination.
- **R7 — Real-Repository Performance & Memory Profile:** wall-clock milliseconds and peak RSS
  (`arks` vs stock `git`) across `status`, `diff`, `log -n 50 --oneline`, `grep`, `blame`,
  `rev-list`, `diff-tree`, and `show` on the real `modootoday/arks` history.

### 4b. Expandable real-world scenario packs (`Pack A`–`Pack D`)

- **Pack A — Advanced Git Porcelain, Patch & History (`R8`–`R9`, Cycle 2 target):**
  - **R8 — Merge Conflicts, `rerere`, Patch Exchange & Checkout Ergonomics:** 3-way merge
    conflict generation, `merge --abort`, conflict resolution + `merge --continue`, `rerere`
    recorded-resolution replay (`rerere.enabled=true`), `format-patch` -> `am` and
    `apply --check --3way`, `cherry-pick -x` and `cherry-pick --no-commit`, `switch -c`/`switch`,
    `restore --staged` and `restore --source`, plus post-write `git fsck --full --strict`.
  - **R9 — Bisect, Bundle, Archive, Notes, Graph Log, Diff & Clean:** automated
    `bisect start/good/bad/run` and `bisect reset`, `bundle create/verify/unbundle` round-trip
    against stock `git`, `archive --format=tar.gz` content check, `notes add/show/list`,
    `log --graph --follow --stat` across a file rename, `diff --word-diff` and `diff --numstat`,
    `clean -fdxn` dry-run + `clean -fd`, plus post-write `git fsck --full --strict`.
- **Pack B — Scale, Monorepo, Storage Formats & LFS (`R10`–`R11`, future cycle):** submodules,
  sparse-checkout cone mode, partial clones (`blob:none`/`tree:0`), native LFS via `arks serve`,
  Reftable v1/v2 + `refs migrate`, SHA-256 interop, and `gc`/`repack`/`commit-graph`/`MIDX`.
- **Pack C — Signing, SSH, Self-Hosted Server & Forge E2E (`R12`–`R13`, future cycle):** SSH
  signing (`gpg.format=ssh`), in-process `arks serve` SSH + `arks daemon`, full `arks serve`
  Web UI/REST/rulesets/webhooks/LFS/CSRF, and `arks hub` full PR/issue/release/search lifecycle.
- **Pack D — Multi-Session Concurrency, IDE Drop-In & Edge Paths (`R14`–`R15`, converged in `v1.3.6`):**
  N-way parallel linked worktrees + `arks lease` + `arks lock` dead-PID recovery, IDE drop-in
  porcelain `-z` commands, and Unicode/symlink/CRLF/executable-bit/unborn-HEAD edge paths.
- **Pack E — Power-User Config (`includeIf`), `.gitignore`, Interactive Rebase (`--autosquash`), Hooks, Stash & Webhook Ops (`R16`–`R17`, Cycle 6 `BATCH_UNRELEASED`):**
  - **R16 — Config `includeIf`, `.gitignore`, Interactive Rebase & History:** `[include]` and
    `[includeIf "gitdir:..."]` / `[includeIf "gitdir/i:..."]` / `[includeIf "onbranch:..."]` +
    `config --show-origin --show-scope`; complex `.gitignore` precedence (`!`, leading `/`,
    trailing `/`, nested `.gitignore`, `.git/info/exclude`, `core.excludesFile`, `check-ignore -v`);
    interactive `rebase -i` (`reword`/`squash`/`fixup`/`drop`/`exec`/`--autosquash` `fixup!`/`squash!`
    / `--onto` / `--update-refs`), `range-diff`, `.mailmap` (`shortlog`/`log`/`check-mailmap`),
    `worktree lock`/`unlock`/`move`/`repair`, `submodule deinit`/`sync`/`--recursive`, and `git fsck --full --strict`.
  - **R17 — Git Hooks, Advanced Stash, Ops Recovery & Server Webhook E2E:** Git hook execution
    (`pre-commit`, `commit-msg`, `pre-push`, `core.hooksPath`), `stash push --include-untracked` /
    `--keep-index` / `stash branch`, `arks serve --github-app-config` HMAC-SHA256 pass/fail-closed
    (`401`/`403`) + `X-GitHub-Delivery` dedup E2E, `arks migrate` round-trip, `arks maintenance run`,
    and `git fsck --full --strict`.

## 5. Friction severity taxonomy (`P0`–`P3`)

| Severity | Definition | Convergence exit bar |
|----------|------------|----------------------|
| **P0** | Repository corruption, stock `git fsck --full --strict` error, unhandled panic, auth/security bypass, or lock/data loss | Must be `0` |
| **P1** | Maintenance routine failure (`D1`–`D4`), exit code or semantic stdout divergence breaking `agy-governance-check.py` or core Git/`gh` workflows | Must be `0` |
| **P2** | Real-world integration gap (missing token/remote auto-detection, missing `--json`/`--jq`/`--paginate` flags, missing `url.*.insteadOf`, `shim`/`doctor` gaps) | Fix all high-ROI blockers; any remaining item explicitly documented |
| **P3** | Unclear error diagnostics, minor UX friction, or non-blocking latency/RSS overhead on large repo commands | Fix high-ROI hotspots; record residual benchmarks honestly |

## 6. Structured telemetry schema (`telemetry.jsonl`)

Every command invoked by the routine harness MUST append one JSON object per line with the
following keys:

```json
{
  "ts": "2026-12-01T08:15:00Z",
  "wave": "baseline|fix|convergence",
  "suite": "R1..R7",
  "level": "D1|D2|D3|D4",
  "personality": "git|gh|arks",
  "argv": ["status", "--porcelain"],
  "exit_code": 0,
  "duration_ms": 12.4,
  "max_rss_kb": 18432,
  "oracle_exit_code": 0,
  "oracle_match": true,
  "fallback_used": false,
  "friction_id": null,
  "severity": null,
  "stderr_excerpt": ""
}
```

## 7. Governance and convergence acceptance

1. Baseline measurement MUST be committed unmodified under
   `.spec/evidence/<ts>-v1-dogfooding-baseline/` (`summary.json`, `telemetry.jsonl`,
   `friction-ledger.md`, `venue-note.txt`).
2. Root-cause fixes in `crates/` MUST land as atomic PRs targeting `v1.0` with `port/all-active`
   (or `port/v2.0`) labels, regression tests, and `arks` routine self-verification logs.
3. Final convergence requires a Docker clean-room receipt under
   `.spec/evidence/<ts>-v1-dogfooding-convergence/` proving `P0 = 0`, `P1 = 0`,
   `fallback_used = 0` across `agy-governance-check.py` `sweep` + `gate`, `git fsck --strict`
   = `0` errors, zero regressions on pin `2.39.5` symmetry / drift / OSV CVE-0 / 18-crate
   packaging, and zero Kinetic leakage.
4. **Decoupled release cadence (`BATCH_UNRELEASED` default):** Dogfooding convergence PRs record
   verified changes under `CHANGELOG.md` `## [Unreleased]` and MUST NOT automatically cut a
   public `v*` release tag per pack. Cutting a public `1.x` patch release requires satisfying
   [[sot:root/external-distribution-and-registry-publishing]] §5 (passing
   `scripts/release-cadence-check.py` with minimum 7-day cooldown and user-visible product code
   changes, or a qualifying `expedited` class / `owner-override`), automated CHANGELOG release
   notes via `scripts/extract-release-notes.py`, and post-release synchronization into `main`
   (`scripts/sync-release-to-main.py` / `.github/workflows/release-main-sync.yml`).
