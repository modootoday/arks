---
title: Release channels
description: Maintainer release-channel operations, OIDC environments, tag publish, and dry-run checks
nav_order: 85
sections:
  - version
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
| Workspace / crate `version` | **`2.2.1`** on `v2.0` (`20` default crates + opt-in `arks-vfs` = `21` publishable crates, starting at [`v2.0.0`](https://github.com/modootoday/arks/releases/tag/v2.0.0)); **`1.3.x`** LTS maintenance continues on `v1.0` (`18` crates). |
| Specification document versions | Internal spec revisions only; never a crates.io or git-tag product release |
| Git tag | Push an annotated tag matching `v*` (for example `v2.2.1` from `v2.0`, or `v1.3.x` LTS patches from `v1.0`) when cutting a public release |
| Published artifact | **Single binary `arks` only** (no separate `arks-daemon`, `arks-hub`, `arks-agent`, or Node.js UI binaries) |

Do **not** bump crate version or cut a `v*` tag from specification revisions alone. See [arks-dod-behavioral](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-dod-behavioral.sot.md), [release-symmetry-precheck](https://github.com/modootoday/arks/blob/main/.spec/sot/release-symmetry-precheck.sot.md), and [external-distribution-and-registry-publishing](https://github.com/modootoday/arks/blob/main/.spec/sot/external-distribution-and-registry-publishing.sot.md).

## Pre-release symmetry gate

`.github/workflows/release.yml` job `dist` requires `symmetry-precheck` (reusable `.github/workflows/release-symmetry.yml` with `block_hub_missing: true`). Missing rows across CLI, daemon, and forge client v1 plus untracked commands block packaging; documented partial rows stay advisory. A green precheck confirms inventory readiness and does not replace Docker clean-room receipts.

## Release artifacts checklist

On a live `v*` tag (after `symmetry-precheck`):

1. Cross-OS **dist** builds of **`arks`** only — 8 universal targets (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, `aarch64-apple-darwin`, `x86_64-apple-darwin`).
2. Archives, `SHA256SUMS`, Ed25519 DSSE attestation (`SHA256SUMS.dsse.json`, fail-closed verified against the binary's embedded verifying keys), self-update manifest (`manifest.json`), CycloneDX 1.5 SBOM (`arks-<tag>-cyclonedx.sbom.json`), Homebrew formula (`arks.rb`), Scoop manifest (`arks.json`), Arch Linux AUR recipes (`PKGBUILD`, `arks-bin.SRCINFO`), and GitHub Artifact Attestations (`actions/attest-build-provenance`).
3. Protected `release-signing` Environment produces the **Draft** GitHub Release with those signed assets, followed by multi-arch GHCR server container publish (`ghcr.io/modootoday/arks`, `linux/amd64` + `linux/arm64`).
4. Approve-gated OIDC registry jobs (`crates`, `npm`, `pypi`, `rubygems`), each enforcing tag policy `v*` and required reviewer `myso-kr`.

## Channel model

All external registry channels use **GitHub Actions OIDC** (no long-lived registry tokens) plus per-registry **Environments**; downstream brand repos (`modootoday/homebrew-tap`, `modootoday/scoop-bucket`) sync dual-line (`arks` + `arks@1`/`arks1`) via zero-secret pull-based workflows:

| Channel / Environment | Job / Workflow | Packaging status (`v2.0.0` dry-run verified) | Live registry status |
|-----------------------|----------------|----------------------------------------------|----------------------|
| `release-signing` (**GitHub Releases**) | `github-release` in `release.yml` | Verified (8-target dist + `SHA256SUMS` + `SHA256SUMS.dsse.json` + `manifest.json` + CycloneDX SBOM + `arks.rb` + `arks.json` + `PKGBUILD`/`.SRCINFO` + attestations) | `1.x` live; `v2.0.0` pending owner tag push |
| **GitHub Pages** | `.github/workflows/pages.yml` (`github-pages`) | Verified (`docs/` Jekyll build + `docs/CNAME`) | **Live** ([arks.build](https://arks.build/)) |
| **Homebrew Tap** | `packaging/homebrew/render_formula.py` → [`modootoday/homebrew-tap`](https://github.com/modootoday/homebrew-tap) | Verified (dual-line `arks` + keg-only `arks@1`; macOS arm64/x64 + Linux x64/arm64) | **Live** (`brew install modootoday/tap/arks` / `arks@1`) |
| **Scoop Bucket** | `packaging/scoop/render_manifest.py` → [`modootoday/scoop-bucket`](https://github.com/modootoday/scoop-bucket) | Verified (dual-line `arks` + `arks1`; Windows 64bit + arm64) | **Live** (`scoop install modootoday/arks` / `arks1`) |
| **Nix Flake** | Root `flake.nix` (`Cargo.lock`) | Verified (`packages.default`, `apps.default`, `devShells.default` across Linux/macOS) | **Live on `main`** (`nix run github:modootoday/arks`) |
| **Arch Linux AUR** | `packaging/aur/render_pkgbuild.py` (`PKGBUILD` + `arks-bin.SRCINFO`) | Verified (emitted on `v*` tag for `x86_64` + `aarch64`; no SSH key in repo) | **Ready (asset-emitted)** — owner SSH push to `aur.archlinux.org` required before claiming AUR live |
| **GHCR Container** | `publish-ghcr` in `release.yml` (`deploy/Dockerfile.release`) | Verified (`linux/amd64` + `linux/arm64`, non-root `arks` user + provenance attestation) | `1.x` live; `v2.0.0` pending owner tag push |
| `crates` (**crates.io**) | `publish-crates` (`scripts/bootstrap-crates-publish.sh`) | Verified (`21/21` crates via `cargo package --locked`) | `18/18` `1.x` OIDC live; 3 new `v2.0` crates (`arks-kinetic`, `arks-revset`, `arks-vfs`) require 1-time owner bootstrap + Trusted Publisher bind |
| `pypi` (**PyPI**, `arks-cli`) | `publish-pypi` (`packaging/pypi/build_wheels.py`) | Verified (8 PEP 427/600/656 wheels incl. Linux arm64 musl, macOS x64, Windows arm64 + `Production/Stable`) | Trusted Publisher bound; `1.x` OIDC live, `v2.0.0` ready |
| `npm` (**npm**, `@modootoday/arks`) | `publish-npm` (`packaging/npm/build_packages.mjs`) | Verified (`@modootoday/arks` + 8 platform packages + offline smoke) | `1.x` pkgs OIDC live; 6 new `v2.0` platform pkgs require 1-time owner bootstrap + Trusted Publisher bind |
| `rubygems` (**RubyGems**, `arks`) | `publish-rubygems` (`packaging/rubygems/build_gems.rb`) | Verified (8 platform gems incl. `arm64-mingw-ucrt` + isolated gem smoke) | Trusted Publisher bound; `1.x` OIDC live, `v2.0.0` ready |

On every `v*` tag: 8-target **dist** binaries, CycloneDX SBOM, Homebrew `arks.rb`, Scoop `arks.json`, Arch AUR `PKGBUILD`/`.SRCINFO`, `manifest.json`, Ed25519-signed `SHA256SUMS.dsse.json`, build provenance attestations, a **draft** GitHub Release with `SHA256SUMS`, and the multi-arch GHCR server container. Paid/signing-constrained catalogs (winget, signed apt repositories, Authenticode, Apple notarization, Chocolatey) remain out of scope.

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

1. Push an annotated or lightweight tag matching `v*` (for example `v1.3.0`).
2. Wait for cross-OS dist builds and draft Release assets.
3. Approve each Environment job you intend to publish (`crates`, `npm`, `pypi`, `rubygems`).
4. Confirm the matching trusted publisher on the registry is bound to workflow `release.yml` and that Environment name before approving.

## Honesty

- Dry-run success verifies packaging and workflow wiring only.
- Live registry publication requires a `v*` tag and explicit owner approval in GitHub Environments.
- Never commit registry tokens, signing keys, or credentials to the repository.

## Next

[Getting started](../getting-started/) [Completeness](../completion/) [Limits](../limits/) [Contribute](../contribute/)
