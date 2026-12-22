---
id: sot:root/multi-line-maintenance-and-session-topology
title: Centralized multi-line maintenance control plane and 4-session agy topology
status: active
created: 2026-11-30T11:35:00Z
updated: 2026-12-22T05:20:00Z
tags: [governance, maintenance, multi-branch, security, cve, backport, agy, parallelism, sessions, changelog, release-cadence, self-healing]
verify: manual
rel:
  depends_on:
    - sot:root/post-ga-maintenance-and-tech-radar
    - sot:root/agy-automated-development
    - sot:root/autonomous-operation
    - sot:root/public-surface
    - sot:root/external-distribution-and-registry-publishing
    - adr:root/20261119220000
    - adr:root/20261128035000
    - adr:root/20261130113500
    - adr:root/20261209020000
    - adr:root/20261222050535
    - research:root/20261201203000
  governs:
    - .github/release-lines.json
    - .github/labels.json
    - .github/dependabot.yml
    - .github/workflows/_reusable-port-policy.yml
    - .github/workflows/port-policy.yml
    - .github/workflows/_reusable-auto-port.yml
    - .github/workflows/auto-port.yml
    - .github/workflows/close-port-conflicts.yml
    - .github/workflows/branch-parity-audit.yml
    - .github/workflows/upstream-radar.yml
    - .github/workflows/daily-sec-patrol.yml
    - .github/workflows/dependabot-auto-merge.yml
    - .github/workflows/release-main-sync.yml
    - scripts/port-control.py
    - scripts/branch-parity-audit.py
    - scripts/daily-sec-patrol.py
    - scripts/invoke-antigravity-agent.py
    - scripts/extract-release-notes.py
    - scripts/release-cadence-check.py
    - scripts/sync-release-to-main.py
    - verify/scripts/test_multi_line_governance.py
    - verify/scripts/test_release_governance.py
    - .agents/skills/sec-autonomous-triage/SKILL.md
    - SECURITY.md
    - CHANGELOG.md
---

# Centralized multi-line maintenance control plane and 4-session `agy` topology

Version **0.6.1**. Normative specification for coordinating concurrent release lines
(`main`, `v1.0`, `v2.0`, and future `v*` lines) and multi-session `agy` operations in
`modootoday/arks` without manual 3-way PR duplication, missed CVE backports, or false
cross-branch lock collisions.

Decision: [[adr:root/20261130113500]]; contention analysis: [[research:root/20261201203000]]. Extends [[sot:root/post-ga-maintenance-and-tech-radar]]
and [[sot:root/agy-automated-development]]. Commit-history law ([[adr:root/20261119220000]],
H1–H7) and clean-room verification honesty ([[sot:root/product-verification-clean-room]])
remain unchanged and binding across every line.

## 1. Single Release-Line Registry (`.github/release-lines.json`)

The default branch (`main`) hosts `.github/release-lines.json` as the sole machine-readable
Source of Truth for active release lines and multi-line governance parameters.

Every entry in `lines[]` MUST declare:

| Field | Semantics |
|-------|-----------|
| `id` | Short stable line identifier (`main`, `v1.0`, `v2.0`, ...) |
| `branch` | Exact remote branch name protected by GitHub rulesets |
| `series` | Version line (`control-plane`, `1.x`, `2.x`, ...) |
| `role` | Operational role (`control-plane-and-public-surface`, `ga-lts`, `next-major`) |
| `status` | Lifecycle state (`active`, `maintenance`, `security-only`, `eol`) |
| `cve_scan` | Boolean; whether central Matrix Upstream Tech Radar scans this branch |
| `msrv_check` | Boolean; whether central Matrix Upstream Tech Radar compiles `--locked` MSRV |
| `port_label` | GitHub label triggering automated porting to this line (e.g. `port/v1.0`) |
| `auto_port_on_all_active` | Boolean; whether `port/all-active` includes this branch |
| `docs_source` | Boolean; exactly one branch (`main`) deploys live `https://arks.build/` via `pages.yml` |
| `feature_freeze` | Boolean; when `true` (e.g. `v1.0`), only security fixes, bug fixes, and line stability hardening are accepted |
| `eol` | ISO-8601 end-of-life date or `null` when open-ended |

All scheduled workflows, reusable port workflows, parity auditors, and
`verify/scripts/agy-governance-check.py` MUST read `.github/release-lines.json` instead of
hardcoding branch lists. Adding a future `v3.0` line or retiring `v1.0` at EOL requires updating
only this manifest and `.github/dependabot.yml`.

## 2. 4-Session Concurrent Operating Topology

When the owner operates four concurrent `agy` sessions simultaneously, each session MUST obey
strictly partitioned base-branch, lane, and path ownership:

| Session ID | Role | Primary Base | Primary Lane(s) | Owned Scope | Explicit Non-Overlap Rules |
|------------|------|--------------|-----------------|-------------|----------------------------|
| `S-v1` | `v1.0` GA Maintenance | `v1.0` | `L-core`, `L-cli`, `L-remote`, `L-hub`, `L-serve`, `L-agent`, `L-verify` (on `v1.0`) | Pure `1.x` crates, tests, clean-room receipts, 1.x bug/security fixes | Feature-frozen (zero Kinetic); never edits `main` live marketing docs; labels cross-line fixes with `port/v2.0` or `port/all-active` |
| `S-v2` | `v2.0` Next-Major Development | `v2.0` | `L-core`, `L-cli`, `L-remote`, `L-hub`, `L-serve`, `L-agent`, `L-verify` (on `v2.0`) | `2.0` Kinetic architecture, `.git/arks/` layout, zero-coercion interop | Isolate shared-core bug/security commits from `v2.0`-only Kinetic commits so cherry-picks stay clean; label `port/v1.0`, `port/all-active`, or `port/none` |
| `S-docs` | Public Surface & Brand | `main` | `L-docs` | `docs/**`, `README.md`, `CONTRIBUTING.md`, brand/site assets on `main` (`https://arks.build/`) | Sole deployer of GitHub Pages; MUST NOT modify `crates/**` or `Cargo.*` directly; MUST NOT duplicate marketing redesigns onto feature-frozen `v1.0` |
| `S-sec` | CVE, Cross-Line Bugs & Control Plane | `main` (control plane) + `v1.0`/`v2.0` (security ports) | `L-security`, `L-gov` | `.github/**`, `scripts/**`, `verify/scripts/**`, `SECURITY.md`, OSV CVE remediation, `port-conflict` resolution | Owns `Cargo.lock` CVE updates and cross-line security parity; coordinates with `S-v1`/`S-v2` via per-base hot-file locks; drives `port/all-active` propagation |

### 2.1 Per-Base-Branch Lock & Cap Semantics

To support all four sessions concurrently without false lock contention while preserving
same-branch conflict safety:

1. **Dedicated Lanes:** `L-docs` (public documentation & brand surface) and `L-security`
   (CVE fixes, security hardening, cross-branch port conflict resolution) are first-class lanes
   alongside `L-core`, `L-cli`, `L-remote`, `L-hub`, `L-serve`, `L-agent`, `L-verify`, and `L-gov`.
2. **Per-Base Lock Scoping:** Ownership Lane exclusivity and Hot-File exclusivity
   (`Cargo.toml`, `Cargo.lock`, etc.) are enforced **per target base branch**
   (`(baseRefName, lane)` and `(baseRefName, hot_file)`). Concurrent PRs targeting different
   release branches (e.g. `S-v1` on `v1.0` and `S-v2` on `v2.0`) MUST NOT trigger false lane or
   hot-file collisions. Concurrent PRs targeting the **same** base branch MUST remain disjoint.
3. **Bounded Multi-Line PR Cap:** Open agent PRs are capped at **3 per base branch** and
   **6 repository-wide** (configured in `.github/release-lines.json` `governance`), allowing all
   four sessions to maintain active PRs while bounding CI and review load.

### 2.2 Priority Hierarchy & Per-Base File-Overlap Arbitration

When multiple sessions or automated patrol runs target the **same** base branch, work MUST obey a
strict priority hierarchy so routine feature PRs never starve or dirty higher-priority security or
port-resolution PRs:

| Priority | Class | Arbitration Rule |
|----------|-------|------------------|
| **P0** | `security-tracking` (OSV CVE > 0) | Preempts all lower-priority work on affected line(s) |
| **P1** | `ci-regression` (persistent red protected branch) | Preempts new ports and features on the red branch |
| **P2** | `dirty-pr` / `red-pr` (`CONFLICTING`/`DIRTY` OR completed required-check `FAILURE`/`TIMED_OUT` open same-repo `auto-port` or `L-security` PR) | Must be rebased or fixed in place before opening any new `port-conflict` PR on the same base branch (prevents Red-PR Head-of-Line Blocking; bypasses total PR cap since no new PR is created) |
| **P3** | `port-conflict` (oldest-first FIFO per target branch) | Serialized per `(target_branch, L-security)`: at most one active `L-security` port PR per base branch at a time |
| **P4** | `agy-approved` (maintainer-approved issue) | Proceeds when P0–P3 queue on the target branch is clear |
| **P5** | Routine feature / refactor work | MUST NOT overlap any file (hot file or non-hot file) or lane claimed by an open PR targeting the same base branch |

## 3. Port-Policy Gate & Automated Cherry-Pick Pipeline

### 3.1 Mandatory Port-Intent Declaration (`port-policy.yml`)

Every Pull Request targeting an active line in `.github/release-lines.json` that either:
- has a PR title or commit subject starting with `fix`, `security`, or `revert` (excluding
  `auto-port`-labeled port PRs), OR
- modifies paths matching `crates/`, `Cargo.toml`, `Cargo.lock`, or `SECURITY.md`,

MUST declare its cross-line propagation intent via at least one GitHub label:

| Label | Meaning |
|-------|---------|
| `port/all-active` | Automatically port to every other active line with `auto_port_on_all_active: true`; lines with `feature_freeze: true` (e.g. `v1.0`) are included only for maintenance PRs (`fix`, `security`, `revert`, or `SECURITY.md` updates) and skipped automatically for `feat`/`perf`/`refactor` PRs |
| `port/main` | Automatically port to `main` |
| `port/v1.0` | Automatically port to `v1.0` (explicit override even on a `feature_freeze: true` line) |
| `port/v2.0` | Automatically port to `v2.0` |
| `port/none` | Explicitly scoped to the single base branch only; PR body MUST include a non-empty `Port-Waiver: <reason>` line |

Missing a required port label or omitting `Port-Waiver:` with `port/none` causes
`scripts/port-control.py policy-check` (invoked via `_reusable-port-policy.yml@main`) to fail
so cross-line omission cannot go unnoticed.

### 3.2 Automated Cherry-Pick & Conflict Escalation (`auto-port.yml`)

When a Pull Request merges (`merged == true`) into a protected branch with one or more `port/*`
labels (or on manual `workflow_dispatch` with `pr_number` + `target_branches`),
`_reusable-auto-port.yml@main` invokes `scripts/port-control.py auto-port`:

1. Resolves target branches from `.github/release-lines.json` (excluding the PR's own base branch,
   any `eol` line, and — for `port/all-active` on non-maintenance `feat`/`perf` PRs — any
   `feature_freeze: true` line unless explicitly targeted via `port/<branch>` or `--targets`).
2. Extracts the PR's linear topic-branch commits (`MERGE_SHA^1..MERGE_SHA^2`) rather than
   cherry-picking the merge commit itself, preserving atomic Conventional Commit subjects for
   `playpilot history-check` (H1–H7).
3. Creates `agy/fix/port-<pr>-to-<line-id>` from fresh `origin/<target>` and applies
   `git cherry-pick -x` using owner noreply author/committer identity and zero forbidden trailers.
4. **On clean apply:** pushes the port branch and opens a Pull Request against `<target>` labeled
   `auto-port` + `port/none` (preventing recursive porting), containing `Ports #<pr>`,
   `Port-Waiver: Automated port of #<pr>`, and a compliant `Parallel Lease` (`Lane: L-security`).
   - Honesty invariant: default `GITHUB_TOKEN` PR creation does not trigger `on: pull_request`
     workflows in GitHub Actions. When the dedicated repository-scoped `ARKS_PORT_BOT_TOKEN`
     secret is provisioned, `auto-port` triggers all required CI workflows automatically and
     enables GitHub native auto-merge (`gh pr merge --auto --merge`) so clean ports merge
     automatically once all 7 required status checks pass. Without `ARKS_PORT_BOT_TOKEN`, the
     workflow falls back to `GITHUB_TOKEN` and annotates the PR body explicitly so a maintainer
     or `S-sec` session triggers CI before merge. It MUST NEVER bypass branch protection or
     force-merge directly.
5. **On merge conflict (complete multi-commit context):** aborts the cherry-pick cleanly and opens
   (or updates) a GitHub issue labeled `port-conflict` + `needs-human` listing the source PR,
   target branch, the **complete ordered list of all topic commits (`Source Commits (N)`)**, the
   failing commit SHA (`commit K of N`), exact conflicting file paths, and the full multi-commit
   `git cherry-pick -x <sha1> ... <shaN>` command so neither Layer 2 nor manual resolution ever
   truncates a multi-commit PR.
6. **Non-default-branch conflict auto-close & post-merge queue drain (`.github/workflows/close-port-conflicts.yml`):**
   GitHub only auto-closes `Fixes #N` when a PR merges into the default branch (`main`). To keep
   `port-conflict` trackers accurate across `v1.0` and `v2.0` and prevent queue stalls, `main`
   hosts a `pull_request_target: [closed]` hook (zero untrusted PR code checkout; runs only when
   `merged == true` into an active line) that:
   - invokes `scripts/port-control.py close-resolved-conflicts` to close ONLY open
     `port-conflict`-labeled issues matched by `Fixes`/`Closes`/`Resolves #N` or by matching
     `Ports #<src>` against `<!-- arks:port-conflict:pr-<src>:to-<base_branch> -->`, emitting
     `closed_issues` for downstream exclusion (eventual-consistency defense);
   - invokes `scripts/port-control.py reconcile-open-ports --base <base_branch> --exclude-issues <closed_issues>`
     to deterministically auto-close stale non-maintenance `auto-port` PRs targeting
     `feature_freeze: true` lines and cleanly auto-rebase `CONFLICTING`/`DIRTY` same-repo
     `agy/fix/port-*` PRs onto fresh `origin/<base_branch>` (using `--force-with-lease` and safe
     H7 auto-merge disable/re-enable); and
   - dispatches `daily-sec-patrol.yml` (best-effort) ONLY when unblocked work actually remains
     (excluding just-closed issues, `in_flight` issues, `needs-owner` issues, and conflicts whose
     `(target_branch, L-security)` lane or PR cap is already occupied) AND no `daily-sec-patrol.yml`
     run is currently queued or in progress.

### 3.3 Unified `CHANGELOG.md` Ledger & Post-Release `main` Sync

Code fixes flow across lines via `auto-port.yml`, whereas release-cut PRs (`chore(release): prepare vX.Y.Z`)
carry `port/none` so line-specific `Cargo.toml` bumps do not collide across `main`, `v1.0`, and `v2.0`.
To prevent `main` (default branch and GitHub Pages source) from lagging behind shipped `v1.0` or `v2.0`
releases:

1. **`main:CHANGELOG.md` is the canonical unified release ledger:** Every shipped `v*` release across
   every active release line (`1.x` GA LTS and future `2.x` releases) MUST be recorded verbatim in
   `main:CHANGELOG.md` in descending SemVer order.
2. **Line-scoped `[Unreleased]` buffers:** `v1.0:CHANGELOG.md` and `v2.0:CHANGELOG.md` each maintain
   their own `## [Unreleased]` batch section for upcoming changes on that line. `v2.0` does not
   duplicate every `1.x` patch section while pre-GA; upon `v2.0` GA promotion into `main` (§6),
   all shipped `1.x` release sections in `main:CHANGELOG.md` MUST be preserved chronologically below
   `2.0.0`.
3. **Deterministic post-release sync (`.github/workflows/release-main-sync.yml` + `scripts/sync-release-to-main.py`):**
   Whenever a `v*` release completes on a non-`main` branch (or via manual `workflow_dispatch`),
   `main` runs `scripts/sync-release-to-main.py` to idempotently insert/update the shipped
   `CHANGELOG.md` section from `<tag>:CHANGELOG.md`, align `SECURITY.md` supported versions,
   update `docs/index.md` `softwareVersion`, and update `docs/release.md` live channel versions,
   opening `agy/gov/sync-release-<tag>-to-main` (`--base main`, `Lane: L-gov`, `port/none`,
   auto-merge via `ARKS_PORT_BOT_TOKEN`).
4. **Fail-closed GitHub Release notes:** `.github/workflows/release.yml` MUST extract GitHub
   Release notes directly from `CHANGELOG.md` via `scripts/extract-release-notes.py` (never
   hardcoded generic stubs; [[sot:root/external-distribution-and-registry-publishing]] §5.2).

### 3.4 Release Cadence & Batching Policy

Normative release cadence parameters are declared in `.github/release-lines.json` (`release_policy`)
and specified in [[sot:root/external-distribution-and-registry-publishing]] §5.1:

- **Scheduled patch cooldown:** Minimum **7 calendar days** between regular `1.x` patch releases,
  requiring at least one user-visible product code change (`crates/`, `packaging/`, or `deploy/`).
- **Batching by default:** Routine maintenance PRs and dogfooding cycles accumulate under
  `## [Unreleased]` (`default_dogfood_release_mode = BATCH_UNRELEASED`).
- **Expedited out-of-band release:** Waives the 7-day cooldown ONLY for `cve-security`,
  `p0-integrity-data-loss`, `severe-regression`, or explicit `owner-override`, enforced pre-tag by
  `scripts/release-cadence-check.py`.

## 4. Centralized Multi-Branch Security Radar, Dependabot & Parity Audit

1. **Matrix Upstream Tech Radar (`.github/workflows/upstream-radar.yml`):**
   - Runs on `main`'s weekly schedule and `workflow_dispatch`.
   - Reads `.github/release-lines.json` (`scripts/port-control.py matrix`) and executes
     `scripts/upstream-tech-radar.py` + `--locked` effective MSRV compile across **every** line
     with `cve_scan: true` (`main`, `v1.0`, `v2.0`).
   - Aggregates all line results into one central Job Summary table. If any active line reports
     OSV `cve_count > 0`, the workflow fails closed and opens/updates a single central
     `security-tracking` GitHub issue with per-branch remediation checkboxes.
2. **Multi-Branch Dependabot & Auto-Merge (`.github/dependabot.yml`, `.github/workflows/dependabot-auto-merge.yml`):**
   - Declares explicit `target-branch` schedules on `main` for `main`, `v1.0`, and `v2.0`
     (`cargo` and `github-actions`). `v1.0` prioritizes security/patch stability; `v2.0` tracks
     minor+patch updates.
   - `.github/workflows/dependabot-auto-merge.yml` listens on `pull_request_target` strictly for
     `dependabot[bot]` PRs (zero checkout of untrusted PR code), verifies via
     `dependabot/fetch-metadata` that the update is `semver-patch` (all lines) or `semver-minor`
     (non-frozen lines only; never `semver-major`), and enables GitHub native `--auto --merge`
     so Dependabot updates merge only after all required checks pass.
3. **Cross-Branch Patch, CVE & Release-Ledger Parity Audit (`.github/workflows/branch-parity-audit.yml`):**
   - Daily schedule + `workflow_dispatch` running `scripts/branch-parity-audit.py`.
   - Audits recently merged `fix`/`security`/`revert` PRs across all active lines against
     `Ports #<pr>` references, `(cherry picked from commit <sha>)` trailers, and `port/none`
     waivers, flagging unported fixes and cross-branch `Cargo.lock` dependency/CVE skew.
   - Audits that every published `v*` GitHub Release is present in `origin/main:CHANGELOG.md` and
     does not carry the legacy generic boilerplate release note stub.
4. **Multi-Line Step 0 Sweep (`verify/scripts/agy-governance-check.py`):**
   - Checks workflow health across **every** active line in `.github/release-lines.json`, enforces
     per-base lane/hot-file locks and multi-line PR caps, and surfaces open `port-conflict` and
     `security-tracking` issues before new work starts.

## 5. Autonomous `S-sec` Patrol, Lane Arbitration & Event-Driven Self-Healing

To detect and remediate CVEs, port conflicts, `DIRTY`/`RED` port PRs, persistent post-merge CI
regressions, and owner-approved bugs without keeping an interactive local IDE open, `main` hosts a
two-layer autonomous patrol pipeline (`.github/workflows/daily-sec-patrol.yml`) paired with
post-merge reconciliation (`.github/workflows/close-port-conflicts.yml`):

1. **Layer 1 — Deterministic Reconciler & Patrol (`scripts/port-control.py reconcile-open-ports` + `scripts/daily-sec-patrol.py`, 6-hour off-peak watchdog `17 */6 * * *`, `issues: [labeled]` for `agy-approved` / `port-conflict` / `security-tracking`, pre-gated post-merge drain, `workflow_dispatch`):**
   - **Singleton workflow serialization:** All real triggers (`schedule`, `workflow_dispatch`, and
     triggering `issues: [labeled]` events) share one workflow concurrency group
     (`daily-sec-patrol-singleton`, `cancel-in-progress: false`) so `issues` and `workflow_dispatch`
     NEVER race or open duplicate PRs; non-trigger labels (e.g., `needs-human`) route to disposable
     no-op groups so they never touch the active queue. Event-driven `issues` triggers run the full
     prioritized sweep (`P0`–`P4`) rather than bypassing priority via `--issue-number`.
   - **Zero-LLM PR reconciliation first:** Before scanning issues, runs `reconcile-open-ports` to
     auto-close stale non-maintenance `auto-port` PRs targeting `feature_freeze: true` lines and
     attempt deterministic clean `git rebase origin/<base>` + `--force-with-lease` (with safe H7
     auto-merge disable/re-enable) on trust-verified same-repo `agy/fix/port-*` PRs in
     `CONFLICTING`/`DIRTY` state.
   - Scans `Cargo.lock` across every active `cve_scan: true` line against `api.osv.dev` and
     creates/updates/closes the central `security-tracking` tracker.
   - Checks the latest post-merge `ci` workflow run on every active branch (`main`, `v1.0`,
     `v2.0`). Transient first-attempt failures (`attempt == 1`) are retried once via
     `gh run rerun --failed`; persistent failures (`attempt >= 2`) open/update a `ci-regression`
     tracker (auto-closed once the branch returns green).
   - Evaluates open `security-tracking` (`P0`), `ci-regression` (`P1`), un-rebasable
     `CONFLICTING`/`DIRTY` or completed required-check-failing `RED` open `auto-port`/`L-security`
     PRs (`P2 dirty-pr` / `P2 red-pr`), `port-conflict` issues (`P3`, oldest-first FIFO per target
     branch), and `agy-approved` issues (`P4`) through a strict **trust gate**:
     - Internal tracker issues (`security-tracking`, `port-conflict`, `ci-regression`) MUST be
       authored by GitHub Actions or a repository maintainer/owner (`admin`/`maintain`/`write`).
     - `agy-approved` issues MUST have the `agy-approved` label applied by a repository
       maintainer/owner (verified via GitHub issue events and collaborator permission APIs).
     - `needs-owner`-labeled issues and PRs are skipped cleanly (`needs_owner`) without invoking Layer 2.
     - Untrusted external issues and fork PRs are NEVER passed to the write-privileged remediation
       agent (prompt-injection defense).
   - **Per-base lane & cap arbitration:** Tracks occupied `(baseRefName, lane)` locks and per-base
     open agent PR counts across healthy open PRs. When a `port-conflict` targets a branch whose
     `(target_branch, L-security)` lane is already occupied by a healthy in-flight PR (or whose
     per-base cap is full), Layer 1 defers it (`lane_occupied` / `base_pr_cap_reached`) instead of
     spawning a colliding concurrent agent; pre-gated post-merge draining (`close-port-conflicts.yml`)
     and the 6-hour watchdog automatically advance the next queued item once that PR merges.
   - **Zero-cost idle guarantee:** When `needs_agent == false` (all lines clean, zero unblocked
     actionable items), Layer 2 is skipped completely (`0` Gemini API calls).
2. **Layer 2 — Conditional Serialized Antigravity Managed Agent (`scripts/invoke-antigravity-agent.py`):**
   - Runs ONLY when Layer 1 sets `needs_agent == true` (or a maintainer explicitly sets
     `force_agent: true` on `workflow_dispatch`) and both `GEMINI_API_KEY` and
     `ARKS_PORT_BOT_TOKEN` secrets are present.
   - Serializes under `daily-sec-patrol-singleton` (plus `remediate` job guard
     `daily-sec-patrol-remediate-${target_branch || 'global'}`) so Layer 1 always inspects fresh
     post-remediation PR state before launching the next Layer 2 run.
   - Invokes Google Gemini Interactions API (`POST /v1beta/interactions`) with
     `agent: "antigravity-preview-09-2026"`, `background: true`, and an isolated remote Linux
     sandbox (`environment.type: "remote"`).
   - **Zero-secret-in-sandbox guarantee:** Passes `ARKS_PORT_BOT_TOKEN` strictly via Egress Proxy
     `network.allowlist[].transform` headers (`Bearer` for `api.github.com`, `Basic` `x-access-token` for
     `github.com`) alongside a minimal domain allowlist (`api.github.com`, `github.com`,
     `raw.githubusercontent.com`, `objects.githubusercontent.com`, `api.osv.dev`, `crates.io`,
     `index.crates.io`, `static.crates.io`, `static.rust-lang.org`, `sh.rustup.rs`). The raw
     PAT NEVER enters sandbox environment variables or files and is redacted from all logs.
   - Follows `.agents/skills/sec-autonomous-triage/SKILL.md`: works strictly on task-scoped
     `agy/fix/*` branches, handles both P2 `dirty-pr` rebases-in-place and full multi-commit P3
     `port-conflict` ports, runs timeout-resilient local gates (`--skip-rust` when sandbox lacks
     `cargo`/`cc`), enables native auto-merge, and deletes the ephemeral sandbox on finish.
   - Preserves A2 boundaries: `ARKS_PORT_BOT_TOKEN` is scoped exclusively to `modootoday/arks`
     without `workflows` scope and cannot bypass protected-branch required checks.
3. **Release-Driven `S-docs` Public-Surface Sync (`.github/workflows/release-docs-sync.yml`):**
   - Mirrors this two-layer, zero-cost-idle, Egress-Proxy `network.allowlist` (`gemini-4-neon`)
     architecture for `S-docs` on `release: [published]` and `workflow_dispatch`, reading committed
     receipts from `v*` release tags and targeting **`main` exclusively** (`Lane: L-docs`,
     `port/none`, default Level A1 `needs-human`). Normative contract: [[sot:root/public-surface]]
     Rule 35 and `.agents/skills/docs-release-sync/SKILL.md`.

## 6. `v2.0` GA Promotion Topology (Option B)

Per [[adr:root/20261209020000]], `modootoday/arks` retains the 3-branch topology (`main`, `v1.0`,
`v2.0`) while promoting `main`'s codebase to the `2.x` GA baseline (`21` crates, Kinetic):

1. `main` carries the `2.x` GA workspace, packaging, deploy, specs, skills, public surface, and
   centralized control-plane workflows.
2. `v1.0` stays the feature-frozen `ga-lts` maintenance line (`18` crates, zero Kinetic) until its
   `eol` date.
3. `v2.0` stays the active `2.x` GA release branch (`21` crates), keeping release-line isolation
   clean alongside `main`.

The code that `v1.0` and `v2.0` share stays symmetric and changes in pairs: decision in
[[adr:root/20261222050535]], rules in [[sot:root/structural-conventions]] (section 9). The feature
freeze of `v1.0` is unchanged. Because `port/all-active` skips `refactor` pull requests on a
feature-frozen line, the `v1.0` half of a structural pair is requested with `port/v1.0` or opened
by hand. `main` follows `v2.0` through the existing ports.

## 7. Verification

1. Unit test suites `python3 -m unittest verify/scripts/test_multi_line_governance.py verify/scripts/test_release_governance.py verify/scripts/test_release_docs_sync.py -v`
   pass (covering manifest loading, `release_policy`, matrix output, port-policy label/waiver
   enforcement, per-base lane/hot-file lock scoping, multi-line PR caps, cross-branch &
   release-ledger parity matching, fail-closed `extract-release-notes.py`, 7-day cadence &
   expedited-class gating in `release-cadence-check.py`, idempotent `sync-release-to-main.py`,
   daily patrol trust-gating/deduplication/idle-skip, and Antigravity invoker payload & secret
   redaction).
2. `python3 -I scripts/port-control.py matrix` emits valid JSON for all active lines in
   `.github/release-lines.json`.
3. `python3 -I verify/scripts/agy-governance-check.py sweep --no-fetch` and `gate` pass cleanly.
4. `python3 -I verify/scripts/public-surface-drift-check.py --strict` passes with `0` errors and
   `0` warnings.
5. Live `workflow_dispatch` runs of `upstream-radar.yml`, `branch-parity-audit.yml`,
   `release-main-sync.yml`, and `daily-sec-patrol.yml` on `main` verify multi-branch coverage
   across `main`, `v1.0`, and `v2.0`.
