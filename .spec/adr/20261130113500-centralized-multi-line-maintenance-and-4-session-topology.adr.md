---
id: adr:root/20261130113500
title: Adopt centralized multi-line maintenance control plane, cherry-pick auto-porting, and 4-session per-base governance
status: active
created: 2026-11-30T11:35:00Z
updated: 2026-11-30T11:35:00Z
tags: [governance, maintenance, multi-branch, cve, backport, agy, parallelism, sessions]
rel:
  depends_on:
    - sot:root/post-ga-maintenance-and-tech-radar
    - sot:root/agy-automated-development
    - sot:root/autonomous-operation
    - adr:root/20261119220000
    - adr:root/20261128035000
---

# Adopt centralized multi-line maintenance control plane, cherry-pick auto-porting, and 4-session per-base governance

## Context

Following `v1.0` GA maintenance and parallel `v2.0` Kinetic development, repository inspection on
2026-11-30 revealed four compounding operational defects:

1. **Three-way manual duplication:** `main`, `v1.0`, and `v2.0` diverged independently
   (`main...v1.0` 11/23, `main...v2.0` 12/92, `v1.0...v2.0` 24/92 commits), requiring manual
   2x–3x duplication of security patches, branding updates, and CI improvements across PRs.
2. **CVE drift across lines:** `RUSTSEC-2026-0620` (`curve25519-dalek` 4.1.3 -> 5.1.0) was
   remediated on `v1.0` (PR #279) and `v2.0`, while `main`'s `Cargo.lock` remained at `4.1.3`.
3. **Scheduled CI blindness on release branches:** GitHub Actions `on: schedule:` and
   `.github/dependabot.yml` run only from the default branch (`main`), leaving `v1.0` and `v2.0`
   without automated weekly OSV CVE scanning, MSRV verification, or Dependabot dependency PRs.
4. **4-session governance mismatch:** The owner operates four concurrent `agy` sessions (`v1.0`,
   `v2.0`, `docs`/public-surface, and `CVE & Bugs`), whereas [[sot:root/agy-automated-development]]
   v0.1.0 enforced a single global cap of 3 open agent PRs and global (non-branch-scoped) lane
   and hot-file locks, causing false cross-branch collisions and lacking dedicated `L-docs` /
   `L-security` lanes.

## Decision

1. **Establish a Single Control-Plane Registry on `main` (`.github/release-lines.json`):**
   - Codified in [[sot:root/multi-line-maintenance-and-session-topology]] v0.1.0.
   - All multi-branch workflows, parity auditors, and `verify/scripts/agy-governance-check.py`
     consume this single JSON manifest rather than hardcoding branch lists.
2. **Adopt label-driven cherry-pick porting over cross-line `git merge` (merge-up):**
   - `v1.0` (pure 1.x GA, zero Kinetic) and `v2.0` (Kinetic + `.git/arks/` layout) have
     deliberate structural divergence; merging `v1.0` into `v2.0` would repeatedly conflict on
     version-scoped docs, OpenAPI specs, and CLI registries.
   - Instead, `fix`/`security`/`revert` PRs and crate/lockfile PRs MUST declare a `port/*` label
     (`port/all-active`, `port/<branch>`, or `port/none` with `Port-Waiver:`), checked by
     `_reusable-port-policy.yml@main`.
   - On merge, `_reusable-auto-port.yml@main` cherry-picks linear topic commits
     (`MERGE_SHA^1..MERGE_SHA^2`, preserving H1–H7 Conventional Commits and owner noreply
     identity) onto each target branch and opens a clean port PR — or files a `port-conflict`
     issue on conflict so nothing is silently dropped.
3. **Centralize scheduled security & parity monitoring on `main` via matrix checkout:**
   - Upgrade `.github/workflows/upstream-radar.yml` to scan every `cve_scan: true` line
     (`main`, `v1.0`, `v2.0`) in one scheduled matrix and manage a single `security-tracking`
     issue on any OSV CVE finding.
   - Expand `.github/dependabot.yml` with explicit `target-branch` entries for `main`, `v1.0`,
     and `v2.0`.
   - Add daily `.github/workflows/branch-parity-audit.yml` (`scripts/branch-parity-audit.py`) to
     detect unported/unwaived bug/security PRs and cross-branch `Cargo.lock` skew.
4. **Formalize the 4-session `agy` operating model with per-base lock scoping:**
   - Partition concurrent sessions cleanly: `S-v1` (`v1.0`), `S-v2` (`v2.0`), `S-docs`
     (`main` / `L-docs`), and `S-sec` (control plane + cross-line security / `L-security` +
     `L-gov`).
   - Add `L-docs` and `L-security` to the normative lane set in
     [[sot:root/agy-automated-development]] v0.2.0.
   - Scope Ownership Lane and Hot-File exclusivity per target `baseRefName`, and adjust open
     agent PR limits to **3 per base branch / 6 repository-wide**.
   - Declare `v1.0` feature-frozen (`security + bugfix + 1.x stability` only) and keep `main`
     as the single GitHub Pages deployment source (`docs_source: true`), eliminating redundant
     marketing/brand duplication onto `v1.0`.
5. **Preserve existing required status-check names verbatim:**
   - Keep `ci.yml` required job names (`lint (fmt + clippy)`, `test (ubuntu-24.04)`,
     `test (windows-2025)`, `test (macos-15)`, `msrv (1.88)`, `History`, `Public surface`)
     unchanged so `main-protected` and `release-branches-protected` rulesets remain intact
     without A2 ruleset mutations.
   - Sync `main`'s `ci.yml` docs/spec-only fast-pass and multi-branch Cargo cache (`v*`) with
     `v1.0`/`v2.0`.

## Consequences

- Every active release line receives automated weekly OSV CVE-0 scanning, locked MSRV checks,
  Dependabot security updates, and daily cross-branch patch-parity auditing from a single control
  plane on `main`.
- Fixing a CVE or shared-core bug on one line automatically generates port PRs (or tracked
  `port-conflict` issues) for all other active lines instead of relying on manual memory.
- All four concurrent `agy` sessions operate without false cross-branch lock collisions while
  strictly preventing same-branch hot-file conflicts.
- Existing `v1.0` and `v2.0` branches connect to the control plane with tiny caller workflows
  referencing `@main` reusable workflows, preventing future workflow logic drift.

## Alternatives considered

- **Git-style `maint -> master` merge-up:** rejected because `v1.0` and `v2.0` already contain
  intentional non-portable divergences (pure-1.x vs Kinetic docs, OpenAPI, CLI registry), making
  full-branch merges noisy and error-prone.
- **Immediate deletion/consolidation of `v1.0` or `v2.0` branches:** rejected as premature while
  `v2.0` is still pre-GA and live `https://arks.build/` deploys from `main`; deferred to the
  documented `v2.0` GA Promotion Runbook ([[sot:root/multi-line-maintenance-and-session-topology]]
  §5).
- **Third-party SaaS backport bots (Mergify / Kodiak):** rejected to avoid external token/app
  dependencies and stay 100% GitHub-native, zero-secret, and auditable in-repo.
