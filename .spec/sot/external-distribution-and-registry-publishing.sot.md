---
id: sot:root/external-distribution-and-registry-publishing
title: External distribution and multi-registry OIDC publishing (D1–D6)
status: active
created: 2026-11-28T07:00:00Z
updated: 2026-11-29T11:00:00Z
tags: [release, distribution, oidc, trusted-publishing, github-pages, crates-io, pypi, npm, rubygems, ghcr, homebrew, sbom, attestation]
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
    - research:root/20261110085731
  governs:
    - .spec/plan/20261128070000-external-distribution-d1-d6.plan.md
    - .github/workflows/pages.yml
    - .github/workflows/release.yml
    - packaging/
    - deploy/Dockerfile.release
    - scripts/release-channel-readiness.sh
---

# External distribution and multi-registry OIDC publishing (D1–D6 + GA expansion)

Version **0.2.0**. Normative specification for shipping **`arks`** across every KEEP external
distribution surface: **GitHub Releases** (with CycloneDX SBOM & build-provenance attestations),
**GitHub Pages**, **`crates.io`**, **`PyPI`**, **`npm`**, **`RubyGems`**, **GHCR** multi-arch
server container (`ghcr.io/modootoday/arks`), and the owner-opened non-cert **Homebrew tap**
(`modootoday/homebrew-tap`) — using **GitHub Actions OIDC Trusted Publishing** and scoped
`GITHUB_TOKEN` permissions (zero long-lived registry tokens in repo secrets) while preserving the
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
- On 2026-11-29 (`v1.0.0` GA), the owner explicitly re-opened the non-cert **Homebrew tap**
  (`modootoday/homebrew-tap`), Linux ARM64/musl target expansion, multi-arch **GHCR** container
  publishing for `arks serve`, and Release CycloneDX SBOM + GitHub Artifact Attestations.

| Channel | Distribution unit(s) | Scope | Auth model | First-publish / release rule (primary source) |
|---------|----------------------|-------|------------|-----------------------------------------------|
| **GitHub Releases** | `arks-<target>.tar.gz` / `.zip` (5 targets: Linux x64 gnu/musl, Linux arm64, macOS arm64, Windows x64) + `SHA256SUMS` + CycloneDX SBOM + `arks.rb` + Artifact Attestations | **LIVE (`v1.0.0`)** | `GITHUB_TOKEN` (`contents: write`, `attestations: write`, `id-token: write`) | Automated on `v*` tag push |
| **GitHub Pages** | `https://modootoday.github.io/arks/` from `docs/` (`jekyll-theme-modootoday`) | **LIVE (D1)** | `GITHUB_TOKEN` (`pages: write`, `id-token: write`) | Automated via `.github/workflows/pages.yml` (`build_type: workflow`) |
| **crates.io** | `arks` (single `[[bin]]`) + 17 library-only `arks-*` workspace crates | **LIVE (D2)** | OIDC `rust-lang/crates-io-auth-action@v1` (`environment: crates`) | Trusted Publisher bound per crate ([crates.io Trusted Publishing](https://crates.io/docs/trusted-publishing), [RFC 3691](https://rust-lang.github.io/rfcs/3691-trusted-publishing-cratesio.html)) |
| **PyPI** | `arks-cli` platform wheels (`manylinux_2_39_x86_64`, `manylinux_2_39_aarch64`, `musllinux_1_2_x86_64`, `macosx_11_0_arm64`, `win_amd64`; installs `arks` binary) | **LIVE (D3)** | OIDC `pypa/gh-action-pypi-publish@release/v1` (`environment: pypi`) | Trusted Publisher bound on `pypi.org` ([PyPI Trusted Publishers](https://docs.pypi.org/trusted-publishers/adding-a-publisher/)) |
| **npm** | `@modootoday/arks` + 3 OIDC-bound platform packages (`@modootoday/arks-linux-x64`, `@modootoday/arks-darwin-arm64`, `@modootoday/arks-win32-x64`) | **LIVE (D4)** | OIDC `npm publish --access public --provenance` (Node 24, `npm >= 11.5.1`, `environment: npm`) | Trusted Publisher bound per package ([npm Trusted Publishers](https://docs.npmjs.com/trusted-publishers/)); additional platform packages (e.g. `linux-arm64`) require one-time bootstrap before OIDC enablement |
| **RubyGems** | `arks` platform gems (`x86_64-linux`, `aarch64-linux`, `x86_64-linux-musl`, `arm64-darwin`, `x64-mingw-ucrt`) | **LIVE (D5)** | OIDC `rubygems/configure-rubygems-credentials@v2.2.0` + `gem push` (`environment: rubygems`) | Trusted Publisher bound (`owner: "255203"`, [RubyGems Trusted Publishing](https://guides.rubygems.org/trusted-publishing/)) |
| **GHCR (`arks serve` container)** | `ghcr.io/modootoday/arks` multi-arch (`linux/amd64`, `linux/arm64`) via `deploy/Dockerfile.release` | **KEEP (GA+)** | `GITHUB_TOKEN` (`packages: write`, `attestations: write`, `id-token: write`) | Automated on `v*` tag push (dry-run builds locally without push); never replaces native CLI as end-user default |
| **Homebrew Tap** | `modootoday/homebrew-tap` (`Formula/arks.rb` rendered by `packaging/homebrew/render_formula.py`) | **LIVE (`v1.0.0`, non-cert)** | Checksummed GitHub Release tarballs (no Apple notarization claimed) | Formula asset emitted on `v*` tags; `brew install modootoday/tap/arks` ([Homebrew Taps](https://docs.brew.sh/How-to-Create-and-Maintain-a-Tap)) |
| **OS signing channels** (`winget`, `apt` GPG, `Chocolatey`, Authenticode, Apple notarization) | — | **OUT / Deferred** | — | Excluded per [[research:root/20261110085731]] § Current release-channel scope (signing-certificate gated) |

## 2. Invariants (normative)

1. **Single published binary:** Only `crates/arks` declares `[[bin]]` (`arks`). The 17 internal
   workspace crates (`arks-config` … `arks-remote`) are **library-only** crates published on
   `crates.io` solely so `cargo install arks` resolves cleanly. No separate `arks-daemon`,
   `arks-hub`, or `arks-agent` binary is ever packaged or published.
2. **Bit-identical wrapper binaries:** PyPI wheels, npm platform packages, RubyGems platform
   gems, Homebrew formula tarballs, and GHCR release containers MUST pack or reference the
   **exact prebuilt `arks` binary bytes** produced by `.github/workflows/release.yml` job `dist` —
   never download binaries over the network during `postinstall` / install hooks, and never spawn
   stock `git` or `gh`.
3. **Zero long-lived registry tokens in repository secrets:** `.github/workflows/release.yml` MUST
   use OIDC (`permissions.id-token: write`) or ephemeral `GITHUB_TOKEN` only. Where a registry
   requires an initial manual first-publish (`crates.io`, `npm`), the owner runs a local bootstrap
   script (`scripts/bootstrap-*.sh`) interactively once, binds the Trusted Publisher in the
   registry UI, and revokes the temporary token — never storing tokens in GitHub Secrets.
4. **Hardened GitHub Environments:** All 4 external registry Environments (`crates`, `npm`, `pypi`,
   `rubygems`) on `modootoday/arks` MUST enforce:
   - Custom deployment branch/tag policy restricted to `v*` tags only (preventing arbitrary branches
     from minting registry OIDC tokens).
   - Required reviewer (`myso-kr`) so live external registry publishes require deliberate owner
     approval.
5. **Real packaging verification in dry-run:** `.github/workflows/release.yml` (`workflow_dispatch`,
   `dry_run=true`) MUST build and locally validate all channel artifacts from the 5-target `dist`
   binaries (PyPI wheels + isolated `pip install --no-index` smoke, npm tarballs + offline smoke,
   RubyGems `.gem` builds + gem smoke, Homebrew `arks.rb` syntax check, CycloneDX SBOM zero-`gix`/
   zero-`celir` check, and `deploy/Dockerfile.release` container smoke) without creating a GitHub
   Release or calling any external publish endpoint.
6. **Honesty boundary:** Local packaging smoke tests and GHA `dry_run=true` greens prove **packaging
   and ops readiness** only — NEVER claim live publish `PASS` for any newly added target, container
   tag, or registry until the corresponding `v*` tag job succeeds live. Homebrew tap installs
   unsigned checksummed tarballs and MUST NOT imply Apple Developer ID notarization.

## 3. Packaging architecture

### 3.1 `crates.io` (D2)

- Root `Cargo.toml` `[workspace.dependencies]` pins explicit `version = "<workspace-version>"`
  alongside every internal `path = "crates/..."` dependency.
- All 18 workspace crates inherit `version.workspace = true`, `license.workspace = true`,
  `repository.workspace = true`, and carry valid `description`, `readme`, `homepage`, `keywords`,
  and `categories` metadata (`publish` enabled).
- Topological publish order (18 crates):
  1. `arks-config`, `arks-hash`, `arks-hostfs`, `arks-oid`, `arks-protocol`
  2. `arks-index`, `arks-net`, `arks-object`, `arks-refs`
  3. `arks-agent`, `arks-pack`
  4. `arks-store`
  5. `arks-lease`, `arks-repo`
  6. `arks-hub`, `arks-server`
  7. `arks-remote`
  8. `arks`
- `publish-crates` in `.github/workflows/release.yml` publishes all 18 crates in topological order
  using `rust-lang/crates-io-auth-action@v1` (short-lived OIDC token), skipping crates whose target
  version is already present on `crates.io` so retries are idempotent.

### 3.2 PyPI binary wheels (D3)

- Tree: `packaging/pypi/` (`pyproject.toml`, `build_wheels.py`).
- PyPI project name: `arks-cli` (normalized PEP 427 wheel prefix `arks_cli`; installs the `arks`
  binary onto `PATH`).
- `build_wheels.py` uses Python 3 standard library (`zipfile`, `hashlib`, `base64`) to pack the
  exact `dist` archives into PEP 427 / PEP 600 / PEP 656 binary wheels:
  - `arks_cli-<ver>-py3-none-manylinux_2_39_x86_64.whl` (`x86_64-unknown-linux-gnu`)
  - `arks_cli-<ver>-py3-none-manylinux_2_39_aarch64.whl` (`aarch64-unknown-linux-gnu`)
  - `arks_cli-<ver>-py3-none-musllinux_1_2_x86_64.whl` (`x86_64-unknown-linux-musl`)
  - `arks_cli-<ver>-py3-none-macosx_11_0_arm64.whl` (`aarch64-apple-darwin`)
  - `arks_cli-<ver>-py3-none-win_amd64.whl` (`x86_64-pc-windows-msvc`)
- Placing the native binary in `<dist>.data/scripts/` exposes `arks` directly on `PATH` inside
  virtualenvs, `pipx`, `uv tool`, and `uvx` with zero Python wrapper startup overhead.

### 3.3 npm platform packages + root shim (D4)

- Tree: `packaging/npm/` (`build_packages.mjs`, `bin/arks.js`).
- `build_packages.mjs` generates 4 OIDC-bound scoped directories under `@modootoday/*` from the
  `dist` archives:
  - `@modootoday/arks-linux-x64` (`"os": ["linux"]`, `"cpu": ["x64"]`, `bin/arks`)
  - `@modootoday/arks-darwin-arm64` (`"os": ["darwin"]`, `"cpu": ["arm64"]`, `bin/arks`)
  - `@modootoday/arks-win32-x64` (`"os": ["win32"]`, `"cpu": ["x64"]`, `bin/arks.exe`)
  - `@modootoday/arks` (root package: `"bin": { "arks": "bin/arks.js" }`, `"optionalDependencies"`
    pinned to the exact version of the 3 `@modootoday/arks-*` platform packages; `bin/arks.js`
    resolves the matching platform package via `require.resolve` and executes the native binary
    directly with inherited stdio and exit code — zero network download at install time).

### 3.4 RubyGems multi-platform gems (D5)

- Tree: `packaging/rubygems/` (`build_gems.rb`, `exe/arks`).
- `build_gems.rb` packs up to 5 platform `.gem` files from the `dist` archives:
  - `arks-<ver>-x86_64-linux.gem` (`libexec/arks` + thin `exe/arks` `Kernel.exec` shim)
  - `arks-<ver>-aarch64-linux.gem` (`libexec/arks` + thin `exe/arks` `Kernel.exec` shim)
  - `arks-<ver>-x86_64-linux-musl.gem` (`libexec/arks` + thin `exe/arks` `Kernel.exec` shim)
  - `arks-<ver>-arm64-darwin.gem` (`libexec/arks` + thin `exe/arks` `Kernel.exec` shim)
  - `arks-<ver>-x64-mingw-ucrt.gem` (`libexec/arks.exe` + thin `exe/arks` shim)
- `publish-rubygems` in `.github/workflows/release.yml` uses
  `rubygems/configure-rubygems-credentials@v2.2.0` (OIDC, `environment: rubygems`, `owner: "255203"`)
  and runs `gem push` on all built `.gem` files.

### 3.5 GitHub Pages (D1)

- Workflow `.github/workflows/pages.yml` builds `docs/` with `actions/jekyll-build-pages@v1` and
  deploys via `actions/deploy-pages@v4` under `environment: github-pages`.
- Live URL: `https://modootoday.github.io/arks/`.

### 3.6 GHCR server container, SBOM, attestations & Homebrew formula

- **GHCR (`publish-ghcr`):** builds multi-arch (`linux/amd64`, `linux/arm64`) server images from
  `deploy/Dockerfile.release` (`ubuntu:24.04` matching runner glibc 2.39, non-root `arks` user)
  wrapping the exact `dist` binaries, publishes to `ghcr.io/modootoday/arks:<ver>` / `:<major>.<minor>` /
  `:<major>` / `:latest`, and signs build provenance via `actions/attest-build-provenance@v2`.
- **Release SBOM & attestations (`github-release`):** generates a CycloneDX 1.5 dependency/license
  SBOM (`arks-<tag>-cyclonedx.sbom.json`) enforcing zero `gix`/`celir`, attaches it alongside
  `SHA256SUMS` and `arks.rb`, and creates GitHub Artifact Attestations (`actions/attest-build-provenance@v2`)
  for the release archives and SBOM.
- **Homebrew formula (`packaging/homebrew/render_formula.py`):** deterministically renders
  `Formula/arks.rb` from `SHA256SUMS` for `modootoday/homebrew-tap` (macOS arm64, Linux x86_64,
  and Linux arm64 when present) and validates Ruby syntax with `ruby -c`.

## 4. Verification

1. **D1:** `https://modootoday.github.io/arks/` returns HTTP 200; all 4 GitHub Environments
   (`crates`, `npm`, `pypi`, `rubygems`) report custom `v*` tag policy and required reviewer
   `myso-kr` via `gh api`.
2. **D2:** `cargo package --locked` / workspace tests / clippy pass across all 18 crates;
   `scripts/bootstrap-crates-publish.sh --dry-run` exits 0.
3. **D3:** `packaging/pypi/build_wheels.py` produces valid PEP 427/600/656 wheels for all 5 targets;
   isolated `venv` `pip install --no-index` + `arks --version` exits 0 with matching semver.
4. **D4:** `packaging/npm/build_packages.mjs` + `npm pack` produces 4 valid tarballs; isolated
   `npm install --offline` + `arks --version` exits 0 with matching semver.
5. **D5:** `packaging/rubygems/build_gems.rb` produces valid `.gem` packages for all 5 targets.
6. **D6 / GA+:** Live GHA `release.yml` (`workflow_dispatch`, `dry_run=true`) builds all 5 targets
   (including `aarch64-unknown-linux-gnu` and `x86_64-unknown-linux-musl`) and passes all channel
   packaging, Homebrew formula, CycloneDX SBOM, and `deploy/Dockerfile.release` container smokes.
