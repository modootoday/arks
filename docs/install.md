---
title: Install & setup
description: Install the single arks binary via shell installer, crates.io, PyPI, npm, RubyGems, or source, and configure shims and completions
nav_order: 25
interactive_widget: install-builder
sections:
  - matrix
  - registries
  - source
  - ergonomics
  - {c: cta, name: next}
---

# Install & setup

**arks** ships as a **single native binary** (`arks`) for 5 prebuilt targets: Linux (`x86_64` glibc, `x86_64` static musl, `arm64`), macOS (`arm64`), and Windows (`x86_64`). There are no separate `arks-daemon`, `arks-hub`, or `arks-agent` binaries to install, and end users never need Docker.

## Choose an installation method

<div id="arks-install-builder" class="arks-widget"></div>

| Method | Command | Best for |
|--------|---------|----------|
| **Shell installer** (Linux / macOS) | `curl -fsSL https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.sh \| bash` | Fastest zero-dependency binary install with automatic `SHA256SUMS` verification & musl/arm64 auto-detection |
| **PowerShell installer** (Windows) | `irm https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.ps1 \| iex` | Windows workstations & CI runners with automatic `SHA256SUMS` verification |
| **Homebrew** (`modootoday/homebrew-tap`) | `brew install modootoday/tap/arks` | macOS (`arm64`) & Linux developers (checksummed release tarballs; unsigned) |
| **Cargo** (`crates.io`) | `cargo install arks` | Rust developers (`rustc 1.85+`) |
| **PyPI** (`arks-cli`) | `pip install arks-cli` (or `uv tool install arks-cli`) | Python environments & CI (5 targets, `Production/Stable`) |
| **npm** (`@modootoday/arks`) | `npm install -g @modootoday/arks` (or `npx @modootoday/arks`) | Node.js / frontend toolchains |
| **RubyGems** (`arks`) | `gem install arks` | Ruby / Jekyll / Rails environments (5 platform gems) |
| **GHCR Container** (`arks serve`) | `docker pull ghcr.io/modootoday/arks:latest` | Multi-arch (`linux/amd64`, `linux/arm64`) self-hosted forge deployments |
| **GitHub Releases** | Download archive + `SHA256SUMS` + CycloneDX 1.5 SBOM from [Releases](https://github.com/modootoday/arks/releases) | Air-gapped or checksum-pinned deploys |

All four language package registries (`crates.io`, `PyPI`, `npm`, `RubyGems`) publish via zero-token GitHub Actions OIDC Trusted Publishing on `v*` releases. See [Release channels](../release/).

## Verify checksums, SBOM, and attestations

```bash
# Verify SHA-256 checksums:
curl -fsSLO https://github.com/modootoday/arks/releases/latest/download/SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS

# Verify GitHub build provenance attestation:
gh attestation verify arks-x86_64-unknown-linux-gnu.tar.gz --repo modootoday/arks
```

Each release also attaches a CycloneDX 1.5 SBOM (`arks-<tag>-cyclonedx.sbom.json`) and a deterministic Homebrew formula (`arks.rb`).

## Build from source

Requires Rust edition 2024 (**MSRV 1.85+**):

```bash
git clone https://github.com/modootoday/arks.git
cd arks
cargo build -p arks --release
./target/release/arks --version
```

## Post-install ergonomics

Once `arks` is on your `PATH`, configure diagnostics, shell completions, and drop-in shims:

```bash
# Check environment, PATH, SSH, and Git compatibility (auto-fix common issues):
arks doctor
arks doctor --fix

# Install shell tab-completions (bash, zsh, or fish):
arks completion --install

# Install non-interactive PATH shims so scripts, IDEs, and agents invoke arks as git / gh:
arks shim install
```

### Everyday CLI conveniences

- **IDE-compatible version string:** Under the `git` personality, `git --version` emits a Git-compatible version string so VS Code, JetBrains IDEs, and build tools recognize it cleanly.
- **Fuzzy typo suggestions:** Mistyped subcommands suggest the closest valid command.
- **Color control:** `diff`, `status`, `log`, and `branch` honor `NO_COLOR`, `ARKS_COLOR`, and TTY detection.
- **SSH config support:** Reads `~/.ssh/config` host aliases, `User`, `Port`, and `IdentityFile` natively.
- **Pure-Rust `--jq`:** Forge JSON commands (`arks pr list --json ... --jq ...`) evaluate filters in-process with zero external `jq` dependency.
- **One-command remote migration:** Mirror an existing repository with `arks migrate --from-url <url>`.

## Next

[Getting started](../getting-started/) [Quickstart & migration](../quickstart-migration/) [CLI personality](../cli-personality/) [Alias `git` → `arks`](../alias-git-arks/) [Workflows](../workflows/)
