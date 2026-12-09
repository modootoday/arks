---
id: adr:root/20261209020000
title: Retain 3-branch topology and promote main codebase to v2.x GA baseline
status: active
created: 2026-12-09T02:00:00Z
updated: 2026-12-09T02:00:00Z
tags: [governance, maintenance, multi-branch, v2, main, release-lines, option-b]
rel:
  depends_on:
    - sot:root/multi-line-maintenance-and-session-topology
    - adr:root/20261130113500
    - sot:root/public-surface
    - sot:root/external-distribution-and-registry-publishing
---

# Retain 3-branch topology and promote `main` codebase to `v2.x` GA baseline

## Context

When [[adr:root/20261130113500]] and [[sot:root/multi-line-maintenance-and-session-topology]]
established the 3-branch control plane (`main`, `v1.0`, `v2.0`), `v2.0` was still pre-GA
(`next-major`), so `main` retained the `1.3.0` (`18`-crate) Rust workspace while hosting
control-plane workflows, GitHub Pages (`docs/`), and multi-line governance specs.

After `v2.0` shipped GA (`v2.0.0`, `v2.1.0`, `v2.2.0`) and `v1.0` entered feature-frozen `1.x`
LTS maintenance (`v1.3.16`), keeping `main` on the `1.3.0` crate tree created three operational
mismatches:

1. Users cloning `main` or installing via `nix run github:modootoday/arks` received `1.3.0`
   crates while `docs/`, `skills/`, `hooks/`, `SECURITY.md`, and `CHANGELOG.md` documented `2.x`
   Kinetic features.
2. `main` lacked `crates/arks-kinetic`, `crates/arks-revset`, and `crates/arks-vfs`, forcing
   manual cross-line strips in SoT frontmatter whenever syncing Kinetic SoTs and skills to `main`.
3. `release.yml`, `ci.yml`, `packaging/`, `deploy/`, and `fuzz/` on `main` remained pinned to the
   legacy `18`-crate layout instead of reflecting the active `2.x` GA architecture.

## Decision (Option B)

1. **Retain the 3-branch topology (`main`, `v1.0`, `v2.0`):**
   - `main` remains the default branch, control-plane host (`.github/release-lines.json`, scheduled
     security/parity workflows, `release-main-sync.yml`), and GitHub Pages source.
   - `v1.0` remains the feature-frozen `1.x` GA LTS maintenance line (`18` crates, zero Kinetic).
   - `v2.0` remains the active `2.x` GA release branch (`21` crates, Kinetic architecture).
2. **Promote `main`'s codebase to the `v2.x` GA baseline (`2.2.0`):**
   - Synchronize `crates/` (`21` crates incl. `arks-kinetic`, `arks-revset`, `arks-vfs`),
     `Cargo.toml`, `Cargo.lock`, `fuzz/`, `packaging/`, `deploy/`, `Dockerfile`, `deny.toml`,
     `clippy.toml`, `v2` `.spec/` specifications and clean-room evidence receipts, and `v2`-aware
     `ci.yml` / `release.yml` onto `main`.
   - Preserve `main`-exclusive control-plane workflows, scripts, governance tests, `.agents/`
     skills (`docs-release-sync`, `sec-autonomous-triage`), and canonical `docs/` / `CHANGELOG.md`
     ledger.

## Consequences

- `main` matches `v2.x` (`2.2.0`) across code, tests, packaging, specs, skills, and public docs.
- Cross-line bug/security fixes can use `port/all-active` or `port/main` / `port/v2.0` cleanly
  without crate-layout or `v2`-spec mismatch between `main` and `v2.0`.
- Updating `main` vs `v2.0` retains the Option B explicit 3-branch sync discipline rather than
  collapsing `v2.0` into `main`.
