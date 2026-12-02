---
title: Getting started
description: Build the native arks CLI and run your first Git-compatible workflows
nav_order: 30
sections:
  - {c: steps, name: build}
  - {c: tabs, name: first}
  - remotes
  - {c: steps, name: alias}
  - self-host
  - {c: cta, name: next}
---

# Getting started

Install **arks** as a normal local CLI and walk through your first repository below. You do not need Docker to use the product — containers are for maintainer verification only.

> **Picking the right onboarding guide:** Use [Install & setup](../install/) for package managers (`crates.io`, `PyPI`, `npm`, `RubyGems`) and checksum verification; stay here for your **first repository & remote walkthrough**; jump to [Quickstart & Migration](../quickstart-migration/) for IDE shims and self-hosted team setup.

## Install or build the native CLI

1. **One-line installer (recommended):** run the platform script from `main` (verifies `SHA256SUMS` automatically and detects Linux arm64/musl), then verify with `arks doctor`:

```bash
# Linux / macOS
curl -fsSL https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.sh | bash
arks doctor

# Windows (PowerShell)
irm https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.ps1 | iex
```

2. **Package managers & prebuilt archives:** install via `brew install modootoday/tap/arks`, Scoop (`modootoday/scoop-bucket`), Nix Flake (`nix run github:modootoday/arks`), `cargo install arks`, `pip install arks-cli`, `npm install -g @modootoday/arks`, `gem install arks`, or download checksummed binaries + CycloneDX 1.5 SBOM from [GitHub Releases](https://github.com/modootoday/arks/releases) — see [Install & setup](../install/) for the interactive recipe builder.
3. **From source (Rust 1.89+):** build locally without installing:

`file:build.sh`

```bash
git clone https://github.com/modootoday/arks.git
cd arks
cargo build -p arks --release
```

Without installing:

`file:help.sh`

```bash
cargo run -p arks -- --help
```

## First repository

### Init and commit

```bash
arks init demo
cd demo
echo "hello from arks" > hello.txt
arks add hello.txt
arks commit -m "Add hello.txt"
arks status
arks log
```

### Inspect with stock Git

```bash
git status
git log --oneline
```

Open the same directory with stock Git if you want a second opinion — the `.git` directory is ordinary Git data.

## Remotes

Smart HTTP remotes use the usual commands:

`file:remote.sh`

```bash
arks clone https://example.com/repo.git
cd repo
arks fetch origin
arks pull
arks push
```

## Alias `git` → `arks`

1. Prefer a shell alias for interactive evaluation.
2. Prefer a PATH shim when scripts or agent runners shell out to `git`.
3. Optional forge peer: `alias gh=arks` (personality `gh`) — see [CLI personality](../cli-personality/).
4. Treat unfinished commands as fail-closed — see [Alias `git` → `arks`](../alias-git-arks/).

`file:alias.sh`

```bash
alias git=arks
# optional:
alias gh=arks
```

## Self-host (optional)

HTTP git wire that is Claimed today (opt out of Partial modules):

```bash
arks serve --no-ssh --no-forge /path/to/repos
```

Full story: [Self-host](../self-host/) · [Ports](../ports/) · honesty bar: [Completeness](../completion/).

## Next

[Common workflows](../workflows/) [Built-in Agent Skills](../agent-skills/) [CLI personality](../cli-personality/) [Concurrent sessions](../concurrent-sessions/) [Limits](../limits/)
