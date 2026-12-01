---
id: sot:root/external-distribution-and-registry-publishing
title: External distribution and multi-registry OIDC publishing (D1–D6)
status: active
created: 2026-11-28T07:00:00Z
updated: 2026-12-01T18:50:00Z
tags: [release, distribution, oidc, trusted-publishing, github-pages, crates-io, pypi, npm, rubygems, ghcr, homebrew, scoop, nix, aur, sbom, attestation, cadence, changelog]
verify: manual
rel:
  depends_on:
    - sot:root/product-naming
    - sot:root/product-intent
    - sot:root/public-surface
    - sot:root/release-symmetry-precheck
    - sot:root/product-finalization-and-release-readiness
    - sot:root/autonomous-operation
    - sot:root/agy-automated-development
    - sot:root/multi-line-maintenance-and-session-topology
    - research:root/20261110085731
  governs:
    - .spec/plan/20261128070000-external-distribution-d1-d6.plan.md
    - .github/release-lines.json
    - .github/workflows/pages.yml
    - .github/workflows/release.yml
    - .github/workflows/release-main-sync.yml
    - packaging/
    - flake.nix
    - deploy/Dockerfile.release
    - scripts/release-channel-readiness.sh
    - scripts/extract-release-notes.py
    - scripts/release-cadence-check.py
    - scripts/sync-release-to-main.py
---

# External distribution and multi-registry OIDC publishing (D1–D6 + Zero-Cost Universal Expansion)

Version **0.4.0**. Normative specification for shipping **`arks`** across every zero-cost external
distribution surface: **GitHub Releases** (8 universal targets + CycloneDX 1.5 SBOM + build
provenance attestations), **GitHub Pages**, **`crates.io`**, **`PyPI`**, **`npm`**, **`RubyGems`**,
**GHCR** multi-arch server container (`ghcr.io/modootoday/arks`), official brand-wide
**Homebrew Tap** (`modootoday/homebrew-tap`), official brand-wide **Scoop Bucket**
(`modootoday/scoop-bucket`), **Nix Flake** (`flake.nix`), and **Arch Linux AUR** recipe assets
(`PKGBUILD` / `.SRCINFO`) — using **GitHub Actions OIDC Trusted Publishing** and scoped
`GITHUB_TOKEN` permissions (zero long-lived secrets in repo secrets) while preserving the
single-binary product invariant ([[sot:root/product-naming]]).

Design research baseline: [[research:root/20261110085731]].
Executable queue (historical D1–D6, archived): [[plan:root/20261128070000]].

## 1. Channel scope and verified package names

Live registry checks confirmed package naming across every KEEP channel:
- `pypi.org/simple/arks/` returned HTTP 200 due to an existing zero-release project, so PyPI uses
  `arks-cli` while installing the `arks` binary (respecting [[sot:root/product-naming]]'s
  no-`git`-substring rule).
- `registry.npmjs.org/arks` triggered npm's typosquatting guard against `arg`/`args`/`yargs`, so
  npm packages live cleanly under the official `@modootoday/*` scope (`@modootoday/arks` plus
  platform packages), installing the `arks` binary.
- On 2026-11-29 (`v1.0.0` GA → `v1.1.0` → universal expansion), the owner explicitly enabled all
  zero-cost distribution platforms: brand-wide `modootoday/homebrew-tap`, brand-wide
  `modootoday/scoop-bucket`, root `flake.nix`, Arch AUR recipe emission, 8-target binary matrix
  (adding `aarch64-unknown-linux-musl`, `x86_64-apple-darwin`, `aarch64-pc-windows-msvc`), multi-arch
  GHCR container publishing, and CycloneDX SBOM + GitHub Artifact Attestations.

| Channel | Distribution unit(s) | Scope | Auth model | First-publish / release rule (primary source) |
|---------|----------------------|-------|------------|-----------------------------------------------|
| **GitHub Releases** | `arks-<target>.tar.gz` / `.zip` (8 universal targets: Linux x64/arm64 × gnu/musl, macOS arm64/x64, Windows x64/arm64) + `SHA256SUMS` + CycloneDX SBOM + `arks.rb` + `arks.json` + `PKGBUILD`/`.SRCINFO` + Artifact Attestations | **LIVE (`v1.1.0`)** | `GITHUB_TOKEN` (`contents: write`, `attestations: write`, `id-token: write`) | Automated on `v*` tag push (5 targets live at `v1.1.0`; 8 targets on next `v*` tag) |
| **GitHub Pages** | `https://modootoday.github.io/arks/` from `docs/` (`jekyll-theme-modootoday`) | **LIVE (D1)** | `GITHUB_TOKEN` (`pages: write`, `id-token: write`) | Automated via `.github/workflows/pages.yml` (`build_type: workflow`) |
| **crates.io** | `arks` (single `[[bin]]`) + 17 library-only `arks-*` workspace crates | **LIVE (`v1.1.0`)** | OIDC `rust-lang/crates-io-auth-action@v1` (`environment: crates`) | Trusted Publisher bound per crate ([crates.io Trusted Publishing](https://crates.io/docs/trusted-publishing), [RFC 3691](https://rust-lang.github.io/rfcs/3691-trusted-publishing-cratesio.html)) |
| **PyPI** | `arks-cli` platform wheels (8 targets: `manylinux_2_39_{x86_64,aarch64}`, `musllinux_1_2_{x86_64,aarch64}`, `macosx_{11_0_arm64,10_12_x86_64}`, `win_{amd64,arm64}`) | **LIVE (`v1.1.0`)** | OIDC `pypa/gh-action-pypi-publish@release/v1` (`environment: pypi`) | Trusted Publisher bound on `pypi.org` ([PyPI Trusted Publishers](https://docs.pypi.org/trusted-publishers/adding-a-publisher/)) |
| **npm** | `@modootoday/arks` + 3 OIDC-bound platform packages (`@modootoday/arks-linux-x64`, `@modootoday/arks-darwin-arm64`, `@modootoday/arks-win32-x64`) | **LIVE (`v1.1.0`)** | OIDC `npm publish --access public --provenance` (Node 24, `npm >= 11.5.1`, `environment: npm`) | Trusted Publisher bound per package ([npm Trusted Publishers](https://docs.npmjs.com/trusted-publishers/)); additional platform packages require one-time bootstrap before OIDC enablement |
| **RubyGems** | `arks` platform gems (7 targets: `x86_64-linux`, `aarch64-linux`, `x86_64-linux-musl`, `aarch64-linux-musl`, `arm64-darwin`, `x86_64-darwin`, `x64-mingw-ucrt`) | **LIVE (`v1.1.0`)** | OIDC `rubygems/configure-rubygems-credentials@v2.2.0` + `gem push` (`environment: rubygems`) | Trusted Publisher bound (`owner: "255203"`, [RubyGems Trusted Publishing](https://guides.rubygems.org/trusted-publishing/)) |
| **GHCR (`arks serve` container)** | `ghcr.io/modootoday/arks` multi-arch (`linux/amd64`, `linux/arm64`) via `deploy/Dockerfile.release` | **LIVE (`v1.1.0`)** | `GITHUB_TOKEN` (`packages: write`, `attestations: write`, `id-token: write`) | Automated on `v*` tag push; never replaces native CLI as end-user default |
| **Homebrew Tap** | Brand-wide `modootoday/homebrew-tap` (`Formula/arks.rb` rendered by `packaging/homebrew/render_formula.py`) | **LIVE (`v1.1.0`, non-cert)** | Checksummed GitHub Release tarballs + zero-secret pull-based sync PRs | `brew install modootoday/tap/arks` ([Homebrew Taps](https://docs.brew.sh/How-to-Create-and-Maintain-a-Tap)); no Apple notarization claimed |
| **Scoop Bucket** | Brand-wide `modootoday/scoop-bucket` (`bucket/arks.json` rendered by `packaging/scoop/render_manifest.py`) | **LIVE (`v1.1.0`, non-cert)** | Checksummed GitHub Release zips + zero-secret pull-based sync PRs | `scoop bucket add modootoday https://github.com/modootoday/scoop-bucket && scoop install modootoday/arks`; no Authenticode signing claimed |
| **Nix Flake** | Root `flake.nix` (`packages.default`, `apps.default`, `devShells.default` via `cargoLock`) | **KEEP (zero-cost)** | Native GitHub Flake (`nix run github:modootoday/arks`) | Zero external account; tracks `Cargo.lock` directly |
| **Arch Linux AUR** | `packaging/aur/render_pkgbuild.py` → `PKGBUILD` + `.SRCINFO` (`arks-bin`, `x86_64` + `aarch64`) | **READY (asset-emitted)** | Owner SSH push to `aur.archlinux.org/arks-bin.git` (no SSH key in repo) | Recipe assets emitted on every `v*` tag; not claimed live on AUR until owner pushes |
| **Paid / OS signing channels** (`winget`, `apt` GPG, `Chocolatey`, Authenticode, Apple notarization) | — | **OUT / Deferred** | — | Excluded per [[research:root/20261110085731]] (paid cert / signing infrastructure) |

## 2. Invariants (normative)

1. **Single published binary:** Only `crates/arks` declares `[[bin]]` (`arks`). The 17 internal
   workspace crates (`arks-config` … `arks-remote`) are **library-only** crates published on
   `crates.io` solely so `cargo install arks` resolves cleanly. No separate `arks-daemon`,
   `arks-hub`, or `arks-agent` binary is ever packaged or published.
2. **Bit-identical wrapper binaries:** PyPI wheels, npm platform packages, RubyGems platform
   gems, Homebrew formula tarballs, Scoop manifests, AUR `arks-bin` recipes, and GHCR release
   containers MUST pack or reference the **exact prebuilt `arks` binary bytes** produced by
   `.github/workflows/release.yml` job `dist` — never download binaries over the network during
   `postinstall` / install hooks, and never spawn stock `git` or `gh`.
3. **Zero long-lived registry tokens in repository secrets:** `.github/workflows/release.yml` MUST
   use OIDC (`permissions.id-token: write`) or ephemeral `GITHUB_TOKEN` only. Downstream brand
   distribution repos (`modootoday/homebrew-tap`, `modootoday/scoop-bucket`) pull release assets
   via their own default `GITHUB_TOKEN` (zero cross-repo PATs).
4. **Hardened GitHub Environments:** All 4 external registry Environments (`crates`, `npm`, `pypi`,
   `rubygems`) on `modootoday/arks` MUST enforce:
   - Custom deployment branch/tag policy restricted to `v*` tags only.
   - Required reviewer (`myso-kr`) so live external registry publishes require deliberate owner
     approval.
5. **Real packaging verification in dry-run:** `.github/workflows/release.yml` (`workflow_dispatch`,
   `dry_run=true`) MUST build and locally validate all channel artifacts from the 8-target `dist`
   binaries (PyPI 8 wheels + venv smoke, npm 4 packages + offline smoke, RubyGems 7 gems + gem
   smoke, Homebrew `arks.rb` syntax check, Scoop `arks.json` schema check, AUR `PKGBUILD`/`.SRCINFO`
   check, CycloneDX SBOM zero-`gix`/zero-`celir` check, static musl linkage check, and
   `deploy/Dockerfile.release` container smoke) without creating a GitHub Release or calling any
   external publish endpoint.
6. **Honesty boundary:** Local packaging smoke tests and GHA `dry_run=true` greens prove **packaging
   and ops readiness** only — NEVER claim live publish `PASS` for any newly added target or channel
   (such as AUR or the 3 new targets before the next `v*` tag) until published live. Homebrew tap
   and Scoop bucket install unsigned checksummed archives and MUST NOT imply Apple notarization or
   Windows Authenticode signing.

## 3. Packaging architecture

### 3.1 `crates.io` (D2)

- Root `Cargo.toml` `[workspace.dependencies]` pins explicit `version = "<workspace-version>"`
  alongside every internal `path = "crates/..."` dependency.
- All 18 workspace crates inherit `version.workspace = true`, `license.workspace = true`,
  `repository.workspace = true`, and carry valid `description`, `readme`, `homepage`, `keywords`,
  and `categories` metadata (`publish` enabled).
- `publish-crates` in `.github/workflows/release.yml` publishes all 18 crates in topological order
  using `rust-lang/crates-io-auth-action@v1` (short-lived OIDC token), skipping already-published
  versions for idempotency.

### 3.2 PyPI binary wheels (D3)

- Tree: `packaging/pypi/` (`pyproject.toml`, `build_wheels.py`).
- PyPI project name: `arks-cli` (normalized PEP 427 wheel prefix `arks_cli`; installs the `arks`
  binary onto `PATH`).
- `build_wheels.py` uses Python 3 standard library (`zipfile`, `hashlib`, `base64`) to pack the
  exact `dist` archives into 8 PEP 427 / PEP 600 / PEP 656 binary wheels:
  - `arks_cli-<ver>-py3-none-manylinux_2_39_x86_64.whl` (`x86_64-unknown-linux-gnu`)
  - `arks_cli-<ver>-py3-none-manylinux_2_39_aarch64.whl` (`aarch64-unknown-linux-gnu`)
  - `arks_cli-<ver>-py3-none-musllinux_1_2_x86_64.whl` (`x86_64-unknown-linux-musl`)
  - `arks_cli-<ver>-py3-none-musllinux_1_2_aarch64.whl` (`aarch64-unknown-linux-musl`)
  - `arks_cli-<ver>-py3-none-macosx_11_0_arm64.whl` (`aarch64-apple-darwin`)
  - `arks_cli-<ver>-py3-none-macosx_10_12_x86_64.whl` (`x86_64-apple-darwin`)
  - `arks_cli-<ver>-py3-none-win_amd64.whl` (`x86_64-pc-windows-msvc`)
  - `arks_cli-<ver>-py3-none-win_arm64.whl` (`aarch64-pc-windows-msvc`)

### 3.3 npm platform packages + root shim (D4)

- Tree: `packaging/npm/` (`build_packages.mjs`, `bin/arks.js`).
- `build_packages.mjs` generates the 4 OIDC-bound scoped directories under `@modootoday/*`
  (`@modootoday/arks`, `arks-linux-x64`, `arks-darwin-arm64`, `arks-win32-x64`).

### 3.4 RubyGems multi-platform gems (D5)

- Tree: `packaging/rubygems/` (`build_gems.rb`, `exe/arks`).
- `build_gems.rb` packs up to 7 platform `.gem` files from the `dist` archives:
  - `x86_64-linux`, `aarch64-linux`, `x86_64-linux-musl`, `aarch64-linux-musl`,
    `arm64-darwin`, `x86_64-darwin`, `x64-mingw-ucrt`.

### 3.5 GitHub Pages (D1)

- Workflow `.github/workflows/pages.yml` builds `docs/` with `actions/jekyll-build-pages@v1` and
  deploys via `actions/deploy-pages` under `environment: github-pages` to
  `https://modootoday.github.io/arks/`.

### 3.6 GHCR container, SBOM, attestations, Homebrew, Scoop, Nix Flake & AUR

- **GHCR (`publish-ghcr`):** builds multi-arch (`linux/amd64`, `linux/arm64`) server images from
  `deploy/Dockerfile.release` (`ubuntu:24.04`, non-root `arks` user), publishes to
  `ghcr.io/modootoday/arks:<ver>` / `:<major>.<minor>` / `:<major>` / `:latest`, and signs build
  provenance via `actions/attest-build-provenance`.
- **Release SBOM & attestations (`github-release`):** generates a CycloneDX 1.5 SBOM
  (`arks-<tag>-cyclonedx.sbom.json`) enforcing zero `gix`/`celir`, attaches `SHA256SUMS`, `arks.rb`,
  `arks.json`, `PKGBUILD`, and `arks-bin.SRCINFO`, and attests release archives + SBOM via
  `actions/attest-build-provenance`.
- **Homebrew formula (`packaging/homebrew/render_formula.py`):** renders `Formula/arks.rb` for
  `modootoday/homebrew-tap` (macOS arm64 + Intel x86_64, Linux x86_64 + arm64).
- **Scoop manifest (`packaging/scoop/render_manifest.py`):** renders `bucket/arks.json` for
  `modootoday/scoop-bucket` (Windows 64bit + arm64 with `checkver` and `autoupdate`).
- **Nix Flake (`flake.nix`):** builds `crates/arks` from `Cargo.lock` across `x86_64-linux`,
  `aarch64-linux`, `x86_64-darwin`, and `aarch64-darwin`.
- **Arch Linux AUR (`packaging/aur/render_pkgbuild.py`):** renders `PKGBUILD` and `.SRCINFO` for
  `arks-bin` (`x86_64` + `aarch64`).

## 4. Verification

1. **D1–D5 (`v1.1.0` live):** Live OIDC publishing verified at `v1.1.0` across GitHub Releases,
   GitHub Pages, GHCR, `modootoday/homebrew-tap` (CI `#46263120194`), `modootoday/scoop-bucket`
   (CI `#46263204629`), `crates.io`, `PyPI`, `npm`, and `RubyGems`.
2. **8-target universal expansion (dry-run `#46264237542` PASS):** Live GHA `release.yml`
   (`workflow_dispatch`, `dry_run=true`) built all 8 targets (`x86_64/aarch64` ×
   `linux-gnu/linux-musl`, `macos arm64/x64`, `windows x64/arm64` on `windows-11-arm`) and passed
   PyPI 8-wheel, npm 4-package, RubyGems 7-gem, Homebrew 4-arch `arks.rb`, Scoop 2-arch
   `arks.json`, AUR `PKGBUILD`/`.SRCINFO`, CycloneDX SBOM, dual static musl, and GHCR container
   smokes, authorizing `v1.2.0` live tag release.

## 5. Release cadence, batching, automated release notes, and `main` ledger sync (normative)

Machine-readable policy defaults live in `.github/release-lines.json` (`release_policy`) and are
enforced by `scripts/extract-release-notes.py`, `scripts/release-cadence-check.py`,
`scripts/sync-release-to-main.py`, and `.github/workflows/release-main-sync.yml`.

### 5.1 Release cadence and batching discipline

1. **Decouple maintenance cycles from public releases:** Routine bug-fix PRs and dogfooding
   improvement cycles accumulate verified changes under the release line's `## [Unreleased]`
   section (`default_dogfood_release_mode = BATCH_UNRELEASED`). Completing a single non-critical
   fix PR or dogfooding scenario pack MUST NOT automatically cut a public `v*` release tag.
2. **Regular maintenance patch train (`Release-Class: scheduled`):**
   - **Minimum cooldown:** At least **7 calendar days** (`regular_patch_min_cooldown_days: 7`)
     since the immediately preceding public release on the same release line (at most 1 scheduled
     patch release per week).
   - **Minimum product-value gate:** At least one user-visible product change under
     `crates/`, `packaging/`, or `deploy/` MUST exist since the previous tag. Spec-only,
     docs-only, CI-only, or dogfooding-harness-only changes MUST NEVER cut a binary or registry
     release.
3. **Expedited out-of-band releases (`Release-Class: expedited` / `owner-override`):**
   Waiving the 7-day cooldown is permitted **ONLY** when the release PR body explicitly records
   one of the canonical expedited classes from `.github/release-lines.json`:
   - `cve-security`: Critical/High CVE or live OSV advisory fix, auth/CSRF/SSRF/sandbox boundary
     bypass, or privilege escalation.
   - `p0-integrity-data-loss`: Repository corruption (`git fsck` failure), unhandled crash/panic
     on core paths, cross-worktree lock/lease isolation bypass, or data loss.
   - `severe-regression`: Confirmed regression introduced by the immediately preceding release.
   - `owner-override`: Explicit owner instruction authorizing an immediate release cut.
4. **Pre-tag gate:** Before pushing any `v*` tag, `python3 -I scripts/release-cadence-check.py`
   MUST pass (validating `Cargo.toml`, `CHANGELOG.md` entry, product-change presence, and
   cooldown or explicit expedited/owner-override rationale).

### 5.2 Fail-closed automated GitHub Release notes

1. **Zero hardcoded boilerplate:** `.github/workflows/release.yml` job `github-release` MUST
   NEVER pass a hardcoded generic `--notes "..."` stub.
2. **Deterministic extraction (`scripts/extract-release-notes.py`):** `github-release` MUST run
   `python3 -I scripts/extract-release-notes.py --tag "$TAG" --changelog CHANGELOG.md --out artifacts/RELEASE_NOTES.md`
   and pass `--notes-file artifacts/RELEASE_NOTES.md` to both `gh release create --draft` and
   draft-reuse `gh release edit`.
3. **Fail-closed contract:** `extract-release-notes.py` MUST exit non-zero if `## [<version>]` is
   absent, empty, or contains placeholder markers (`TBD`, `TODO`), and MUST append a standardized
   `### Supply Chain & Distribution` block (8 targets, `SHA256SUMS`, CycloneDX SBOM, Homebrew /
   Scoop / AUR recipes, `gh attestation verify`, GHCR tag, and Full Changelog compare link).
4. **Dry-run verification:** `dry-run-smoke` in `.github/workflows/release.yml` MUST execute
   `scripts/extract-release-notes.py` against `CHANGELOG.md` so extractor regressions fail before
   tagging.

### 5.3 Multi-line `CHANGELOG.md` ledger and mandatory post-release `main` sync

1. **Unified repository ledger on `main`:** `main:CHANGELOG.md` is the canonical public release
   ledger recording **every** shipped public release across all release lines (`1.x` GA LTS and
   future `2.x` releases) in descending SemVer order.
2. **Per-line `[Unreleased]` separation:** Each active release branch (`v1.0`, `v2.0`) maintains
   its own `## [Unreleased]` batch buffer and its own shipped sections. When `v2.0` promotes into
   `main`, all shipped `1.x` sections on `main:CHANGELOG.md` MUST be preserved chronologically so
   no release history is ever lost.
3. **Mandatory post-release `main` sync DoD:** Every public release cut on a non-`main` branch
   (`v1.0` or `v2.0`) MUST synchronize its shipped `CHANGELOG.md` section, `SECURITY.md` active
   version row, `docs/index.md` `softwareVersion`, and `docs/release.md` live channel status onto
   `main` via deterministic `scripts/sync-release-to-main.py` and
   `.github/workflows/release-main-sync.yml` (`agy/gov/sync-release-<tag>-to-main`, `Lane: L-gov`,
   `port/none`).

