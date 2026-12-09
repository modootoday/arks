---
title: Install & setup
description: Install the single arks binary via shell installer, crates.io, PyPI, npm, RubyGems, or source, and configure shims and completions
nav_order: 25
interactive_widget: install-builder
sections:
  - {name: matrix, visual: install-builder}
  - registries
  - source
  - ergonomics
  - {c: cta, name: next}
---

# Install & setup

**arks** ships as a **single native binary** (`arks`) across 8 universal targets (`linux-x86_64` glibc & musl, `linux-arm64` glibc & musl, `macos-arm64`, `macos-x86_64`, `windows-x86_64`, `windows-arm64`). There are no separate `arks-daemon`, `arks-hub`, or `arks-agent` binaries to install, and end users never need Docker.

## Choose an installation method

| Method | Command | Best for |
|--------|---------|----------|
| **Shell installer** (Linux / macOS) | `curl -fsSL https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.sh \| bash` | Fastest zero-dependency binary install with automatic `SHA256SUMS` verification, glibc/musl floor detection, & arch auto-detection |
| **PowerShell installer** (Windows) | `irm https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.ps1 \| iex` | Windows workstations & CI runners (`x64` / `arm64` auto-detection + `SHA256SUMS` verification) |
| **Homebrew** (`modootoday/homebrew-tap`) | `brew install modootoday/tap/arks` | macOS & Linux developers (brand-wide tap; checksummed unsigned release tarballs) |
| **Scoop** (`modootoday/scoop-bucket`) | `scoop bucket add modootoday https://github.com/modootoday/scoop-bucket && scoop install modootoday/arks` | Windows developers (brand-wide bucket; checksummed unsigned release zips) |
| **Nix Flake** (`flake.nix`) | `nix run github:modootoday/arks -- --version` (or `nix profile install github:modootoday/arks`) | NixOS, Linux, and macOS declarative environments (tracks `Cargo.lock`) |
| **Cargo** (`crates.io`) | `cargo install arks` | Rust developers (`rustc 1.89+`) |
| **PyPI** (`arks-cli`) | `pip install arks-cli` (or `uv tool install arks-cli`) | Python environments & CI (8 binary wheels, `Production/Stable`) |
| **npm** (`@modootoday/arks`) | `npm install -g @modootoday/arks` (or `npx @modootoday/arks`) | Node.js / frontend toolchains |
| **RubyGems** (`arks`) | `gem install arks` | Ruby / Jekyll / Rails environments (7 platform gems) |
| **GHCR Container** (`arks serve`) | `docker pull ghcr.io/modootoday/arks:latest` | Multi-arch (`linux/amd64`, `linux/arm64`) self-hosted forge deployments |
| **GitHub Releases** | Download archive + `SHA256SUMS` + CycloneDX 1.5 SBOM from [Releases](https://github.com/modootoday/arks/releases) | Air-gapped or checksum-pinned deploys (22 assets incl. Arch AUR `PKGBUILD` / `.SRCINFO`) |

All four language package registries (`crates.io`, `PyPI`, `npm`, `RubyGems`) publish via zero-token GitHub Actions OIDC Trusted Publishing on `v*` releases. See [Release channels](../release/).

On Linux (`x86_64` and `aarch64`), `scripts/install.sh` inspects host glibc (`getconf GNU_LIBC_VERSION` / `ldd --version`) against the release `manifest.json` `min_glibc` floor (`2.39` by default) and automatically selects the static `-musl` archive whenever the host uses musl, has an older glibc (for example Ubuntu 22.04 `2.35`, Debian 12 `2.36`, or RHEL 9 `2.34`), or reports an unknown libc version. Set `ARKS_LIBC=gnu` or `ARKS_LIBC=musl` (or `ARKS_MIN_GLIBC=X.Y`) to override.

## Verify checksums, SBOM, and attestations

```bash
# Verify SHA-256 checksums:
curl -fsSLO https://github.com/modootoday/arks/releases/latest/download/SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS

# Verify GitHub build provenance attestation:
gh attestation verify arks-x86_64-unknown-linux-gnu.tar.gz --repo modootoday/arks
```

Each release attaches a CycloneDX 1.5 SBOM (`arks-<tag>-cyclonedx.sbom.json`), a deterministic Homebrew formula (`arks.rb`), a Scoop manifest (`arks.json`), and Arch Linux AUR recipe assets (`PKGBUILD`, `arks-bin.SRCINFO`).

## Build from source

Requires Rust edition 2024 (**MSRV 1.89+**):

```bash
git clone https://github.com/modootoday/arks.git
cd arks
cargo build -p arks --release
./target/release/arks --version

# Optional: include pure-Rust arks-vfs virtual tree projection / FUSE v7 codec
# (omitted from default builds to keep static musl binaries dependency-free):
cargo build -p arks --release --features vfs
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

[Arks Kinetic](../kinetic/) [Getting started](../getting-started/) [Quickstart & migration](../quickstart-migration/) [CLI personality](../cli-personality/)
