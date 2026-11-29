---
title: Release channels
description: Maintainer release-channel operations, OIDC environments, tag publish, and dry-run checks
nav_order: 85
sections:
  - model
  - dry-run
  - live
  - honesty
  - {c: cta, name: next}
---

# Release channels

Maintainer notes for shipping **arks** binaries and language-registry packages. End users can install via the one-line installer, GitHub Release archives, or from source (see [Getting started](../getting-started/)).

## Version and tag strategy

| Layer | Rule |
|-------|------|
| Workspace / crate `version` | **`1.0.0`** on `main` (first public binary release [`v0.1.0`](https://github.com/modootoday/arks/releases/tag/v0.1.0); all 18 workspace crates packaged and verified for crates.io, with only `crates/arks` declaring `[[bin]]`) |
| Specification document versions | Internal spec revisions only; never a crates.io or git-tag product release |
| Git tag | Push an annotated tag matching `v*` (for example `v1.0.0`) when cutting a public release |
| Published artifact | **Single binary `arks` only** (no separate `arks-daemon`, `arks-hub`, or `arks-agent` release binaries) |

Do **not** bump crate version or cut a `v*` tag from specification revisions alone. See [arks-dod-behavioral](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-dod-behavioral.sot.md), [release-symmetry-precheck](https://github.com/modootoday/arks/blob/main/.spec/sot/release-symmetry-precheck.sot.md), and [external-distribution-and-registry-publishing](https://github.com/modootoday/arks/blob/main/.spec/sot/external-distribution-and-registry-publishing.sot.md).

## Pre-release symmetry gate

`.github/workflows/release.yml` job `dist` requires `symmetry-precheck` (reusable `.github/workflows/release-symmetry.yml` with `block_hub_missing: true`). Missing rows across CLI, daemon, and forge client v1 plus untracked commands block packaging; documented partial rows stay advisory. A green precheck confirms inventory readiness and does not replace Docker clean-room receipts.

## Release artifacts checklist

On a live `v*` tag (after `symmetry-precheck`):

1. Cross-OS **dist** builds of **`arks`** only (`linux-gnu`, `windows-msvc`, `aarch64-apple-darwin`).
2. Archives plus `SHA256SUMS` (checksum / unsigned).
3. **Draft** GitHub Release with those assets.
4. Approve-gated OIDC registry jobs (`crates`, `npm`, `pypi`, `rubygems`), each enforcing tag policy `v*` and required reviewer `myso-kr`.

## Channel model

All external registry channels use **GitHub Actions OIDC** (no long-lived registry tokens) plus per-registry **Environments**:

| Channel / Environment | Job / Workflow | Packaging status | Live registry status |
|-----------------------|----------------|------------------|----------------------|
| **GitHub Releases** | `github-release` in `release.yml` | Ready (3-OS archives + `SHA256SUMS`) | **Live (`v0.1.0`+)** |
| **GitHub Pages** | `.github/workflows/pages.yml` (`github-pages`) | Ready (`docs/` Jekyll build) | **Live** ([modootoday.github.io/arks](https://modootoday.github.io/arks/)) |
| `crates` (**crates.io**) | `publish-crates` (`scripts/bootstrap-crates-publish.sh`) | Verified (`18/18` crates via `cargo package --locked`) | `18/18` bootstrapped at `0.1.0`; Trusted Publishers bound; OIDC live (`v0.1.1`+) |
| `pypi` (**PyPI**, `arks-cli`) | `publish-pypi` (`packaging/pypi/build_wheels.py`) | Verified (3 PEP 427/600 wheels + venv pip smoke) | Trusted Publisher bound; OIDC live (`v0.1.1`+) |
| `npm` (**npm**, `@modootoday/arks`) | `publish-npm` (`packaging/npm/build_packages.mjs`) | Verified (`@modootoday/arks` + 3 scoped platform pkgs + offline smoke) | Trusted Publishers bound on all 4 `@modootoday/*` pkgs; OIDC live (`v0.1.1`+) |
| `rubygems` (**RubyGems**, `arks`) | `publish-rubygems` (`packaging/rubygems/build_gems.rb`) | Verified (3 platform gems + isolated gem smoke) | Trusted Publisher bound (`owner: "255203"`); OIDC live (`v0.2.0`+) |

Ungated on every `v*` tag: cross-OS **dist** binaries and a **draft** GitHub Release with `SHA256SUMS`. Signing-constrained catalogs (winget, signed apt repositories, Authenticode, Apple notarization, Chocolatey) remain out of scope.

Trusted publishers must be configured in each registry UI; workflow YAML cannot register external accounts. Design details live in [external-distribution-and-registry-publishing](https://github.com/modootoday/arks/blob/main/.spec/sot/external-distribution-and-registry-publishing.sot.md) and `.github/workflows/release.yml`.

## Dry-run (not a live publish receipt)

From the Actions UI, run the **release** workflow with **dry_run** enabled (`workflow_dispatch`):

1. Builds the full dist matrix and checksums.
2. Prints a readiness report (`scripts/release-channel-readiness.sh`).
3. Does **not** create a GitHub Release and does **not** publish to external registries.

A green dry-run confirms release wiring is ready, not that crates.io, npm, PyPI, or RubyGems published.

Local structural check (no secrets required):

```bash
bash scripts/release-channel-readiness.sh
```

## Live tag publish

1. Push an annotated or lightweight tag matching `v*` (for example `v1.1.0`).
2. Wait for cross-OS dist builds and draft Release assets.
3. Approve each Environment job you intend to publish (`crates`, `npm`, `pypi`, `rubygems`).
4. Confirm the matching trusted publisher on the registry is bound to workflow `release.yml` and that Environment name before approving.

## Honesty

- Dry-run success verifies packaging and workflow wiring only.
- Live registry publication requires a `v*` tag and explicit owner approval in GitHub Environments.
- Never commit registry tokens, signing keys, or credentials to the repository.

## Next

[Getting started](../getting-started/) [Completeness](../completion/) [Limits](../limits/) [Contribute](../contribute/)
