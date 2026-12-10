---
title: Release channels
description: Maintainer release-channel operations, OIDC environments, tag publish, and dry-run checks
nav_order: 85
sections:
  - version
  - lines
  - precheck
  - artifacts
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
| Workspace / crate `version` | **`1.3.0`** on `main` (first public binary release [`v0.1.0`](https://github.com/modootoday/arks/releases/tag/v0.1.0), first GA [`v1.0.0`](https://github.com/modootoday/arks/releases/tag/v1.0.0), latest `1.x` LTS tag [`v1.3.13`](https://github.com/modootoday/arks/releases/tag/v1.3.13) on `v1.0`, latest `2.x` GA tag [`v2.1.0`](https://github.com/modootoday/arks/releases/tag/v2.1.0) on `v2.0`; all 21 workspace crates packaged and verified for crates.io on `v2.0`, with only `crates/arks` declaring `[[bin]]`) |
| Specification document versions | Internal spec revisions only; never a crates.io or git-tag product release |
| Git tag | Push an annotated tag matching `v*` (for example `v2.2.3`) when cutting a public release |
| Published artifact | **Single binary `arks` only** (no separate `arks-daemon`, `arks-hub`, or `arks-agent` release binaries) |

Do **not** bump crate version or cut a `v*` tag from specification revisions alone. See [arks-dod-behavioral](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-dod-behavioral.sot.md), [release-symmetry-precheck](https://github.com/modootoday/arks/blob/main/.spec/sot/release-symmetry-precheck.sot.md), and [external-distribution-and-registry-publishing](https://github.com/modootoday/arks/blob/main/.spec/sot/external-distribution-and-registry-publishing.sot.md).

## Active release lines & maintenance

Release-line lifecycle, automated backporting, and multi-branch security scans are governed centrally from [`main`](https://github.com/modootoday/arks/blob/main/.github/release-lines.json) (see also [`SECURITY.md`](https://github.com/modootoday/arks/blob/main/SECURITY.md)):

| Release line | Branch | Status | Scope & automation |
|--------------|--------|--------|--------------------|
| **Control plane & docs** | `main` | Active default branch | Sole source for [`arks.build`](https://arks.build/) (`pages.yml`), shared control-plane workflows, and OSV CVE-0 baseline |
| **`1.x` GA LTS** | `v1.0` | Maintenance (feature-frozen) | Security fixes, bug fixes, and `1.x` stability hardening (`v1.0.0`–`v1.3.16`, planned EOL `2027-11-30`) |
| **`2.x` GA current** | `v2.0` | Active GA | Next-major features (opt-in Kinetic engine and canonical `.git/arks/` layout; `v2.0.0`–`v2.2.2`) |

- **Cross-line backport policy:** Bug and security fixes declare propagation intent via labels (`port/all-active`, `port/<line>`, or `port/none` with a documented `Port-Waiver:`); merged fixes cherry-pick automatically through `.github/workflows/auto-port.yml`.
- **Release cadence & batching:** Routine maintenance fixes accumulate under `CHANGELOG.md` `[Unreleased]` with a minimum **7-day cooldown** between scheduled `1.x` patch releases (and require user-visible product code changes). Expedited out-of-band releases waive the cooldown only for Critical/High security fixes, repository-integrity / data-loss fixes, severe regressions, or explicit maintainer override (`scripts/release-cadence-check.py`).
- **Automated release notes & `main` ledger sync:** `.github/workflows/release.yml` extracts GitHub Release notes directly from `CHANGELOG.md` via `scripts/extract-release-notes.py` (fail-closed), and `.github/workflows/release-main-sync.yml` synchronizes every shipped release entry and public channel version back onto `main`.
- **Centralized multi-branch scans:** Weekly **Upstream Tech Radar** (`upstream-radar.yml`) and daily **Branch Parity Audit** (`branch-parity-audit.yml`) verify `Cargo.lock` OSV advisories, `--locked` MSRV compilation, unported patches, and release-ledger parity across every active line declared in `.github/release-lines.json`.

## Pre-release symmetry gate

`.github/workflows/release.yml` job `dist` requires `symmetry-precheck` (reusable `.github/workflows/release-symmetry.yml` with `block_hub_missing: true`). Missing rows across CLI, daemon, and forge client v1 plus untracked commands block packaging; documented partial rows stay advisory. A green precheck confirms inventory readiness and does not replace Docker clean-room receipts.

## Release artifacts checklist

On a live `v*` tag (after `symmetry-precheck`):

1. Cross-OS **dist** builds of **`arks`** only — 8 universal targets (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, `aarch64-apple-darwin`, `x86_64-apple-darwin`).
2. Archives, `SHA256SUMS`, CycloneDX 1.5 SBOM (`arks-<tag>-cyclonedx.sbom.json`), Homebrew formula (`arks.rb`), Scoop manifest (`arks.json`), Arch Linux AUR recipes (`PKGBUILD`, `arks-bin.SRCINFO`), and GitHub Artifact Attestations (`actions/attest-build-provenance`).
3. **Draft** GitHub Release with those assets, followed by multi-arch GHCR server container publish (`ghcr.io/modootoday/arks`, `linux/amd64` + `linux/arm64`).
4. Approve-gated OIDC registry jobs (`crates`, `npm`, `pypi`, `rubygems`), each enforcing tag policy `v*` and required reviewer `myso-kr`.

## Channel model

All external registry channels use **GitHub Actions OIDC** (no long-lived registry tokens) plus per-registry **Environments**; downstream brand repos (`modootoday/homebrew-tap`, `modootoday/scoop-bucket`) sync via zero-secret pull-based workflows:

| Channel / Environment | Job / Workflow | Packaging status | Live registry status |
|-----------------------|----------------|------------------|----------------------|
| **GitHub Releases** | `github-release` in `release.yml` | Verified (8-target dist + `SHA256SUMS` + `SHA256SUMS.dsse.json` + CycloneDX SBOM + `arks.rb` + `arks.json` + `PKGBUILD`/`.SRCINFO` + attestations) | **Live ([`v2.2.2`](https://github.com/modootoday/arks/releases/tag/v2.2.2) — 24 assets published)** |
| **GitHub Pages** | `.github/workflows/pages.yml` (`github-pages`) | Verified (`docs/` Jekyll build + `docs/CNAME`) | **Live** ([arks.build](https://arks.build/)) |
| **Homebrew Tap** | `packaging/homebrew/render_formula.py` → [`modootoday/homebrew-tap`](https://github.com/modootoday/homebrew-tap) | Verified (brand-wide tap; checksummed unsigned release tarballs; macOS arm64/x64 + Linux x64/arm64) | **Live (`2.2.2`)** (`brew install modootoday/tap/arks`) |
| **Scoop Bucket** | `packaging/scoop/render_manifest.py` → [`modootoday/scoop-bucket`](https://github.com/modootoday/scoop-bucket) | Verified (brand-wide Windows bucket; checksummed unsigned release zips; 64bit + arm64) | **Live (`2.2.2`)** (`scoop bucket add modootoday https://github.com/modootoday/scoop-bucket && scoop install modootoday/arks`) |
| **Nix Flake** | Root `flake.nix` (`Cargo.lock`) | Verified (`packages.default`, `apps.default`, `devShells.default` across Linux/macOS) | **Live on `main`** (`nix run github:modootoday/arks`) |
| **Arch Linux AUR** | `packaging/aur/render_pkgbuild.py` (`PKGBUILD` + `arks-bin.SRCINFO`) | Verified (emitted on `v*` tag for `x86_64` + `aarch64`; no SSH key in repo) | **Ready (asset-emitted)** — owner SSH push to `aur.archlinux.org` required before claiming AUR live |
| **GHCR Container** | `publish-ghcr` in `release.yml` (`deploy/Dockerfile.release`) | Verified (`linux/amd64` + `linux/arm64`, non-root `arks` user + provenance attestation) | **Live (`v2.2.2`)** (`ghcr.io/modootoday/arks:latest`) |
| `crates` (**crates.io**) | `publish-crates` (`scripts/bootstrap-crates-publish.sh`) | Verified (`21/21` crates via `cargo package --locked`) | Trusted Publishers bound; **OIDC live (`2.2.2`)** |
| `pypi` (**PyPI**, `arks-cli`) | `publish-pypi` (`packaging/pypi/build_wheels.py`) | Verified (8 PEP 427/600/656 wheels incl. Linux arm64 musl, macOS x64, Windows arm64 + `Production/Stable`) | Trusted Publisher bound; **OIDC live (`2.2.2`, 8 wheels)** |
| `npm` (**npm**, `@modootoday/arks`) | `publish-npm` (`packaging/npm/build_packages.mjs`) | Verified (`@modootoday/arks` + 8 OIDC-bound scoped platform pkgs + offline smoke) | Trusted Publishers bound on all 9 `@modootoday/*` pkgs; **OIDC live (`2.2.2`)** |
| `rubygems` (**RubyGems**, `arks`) | `publish-rubygems` (`packaging/rubygems/build_gems.rb`) | Verified (8 platform gems incl. Linux arm64 musl & macOS x64 + isolated gem smoke) | Trusted Publisher bound (`owner: "255203"`); **OIDC live (`2.2.2`, 8 platform gems)** |

Ungated on every `v*` tag: 8-target **dist** binaries, CycloneDX SBOM, Homebrew `arks.rb`, Scoop `arks.json`, Arch AUR `PKGBUILD`/`.SRCINFO`, build provenance attestations, a **draft** GitHub Release with `SHA256SUMS`, and the multi-arch GHCR server container. Paid/signing-constrained catalogs (winget, signed apt repositories, Authenticode, Apple notarization, Chocolatey) remain out of scope.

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

1. Push an annotated or lightweight tag matching `v*` (for example `v2.2.3`).
2. Wait for cross-OS dist builds and draft Release assets.
3. Approve each Environment job you intend to publish (`crates`, `npm`, `pypi`, `rubygems`).
4. Confirm the matching trusted publisher on the registry is bound to workflow `release.yml` and that Environment name before approving.

## Honesty

- Dry-run success verifies packaging and workflow wiring only.
- Live registry publication requires a `v*` tag and explicit owner approval in GitHub Environments.
- Never commit registry tokens, signing keys, or credentials to the repository.

## Next

[Getting started](../getting-started/) [Completeness](../completion/) [Limits](../limits/) [Contribute](../contribute/)
