<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/icons/arks-icon-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/icons/arks-icon-mono.svg" />
    <img src="docs/assets/icons/arks-icon.svg" alt="arks logo" width="88" height="88" />
  </picture>
</p>

<h1 align="center">arks for Git</h1>

<p align="center">
  <strong>Agent Revision Kinetic System</strong>: a native Rust, Git-compatible revision CLI and self-hosted forge built for high-concurrency multi-session workflows.
</p>

<p align="center">
  <a href="https://github.com/modootoday/arks/actions/workflows/ci.yml"><img src="https://github.com/modootoday/arks/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/modootoday/arks/releases"><img src="https://img.shields.io/github/v/release/modootoday/arks?label=release" alt="Release" /></a>
  <a href="https://arks.build/"><img src="https://img.shields.io/badge/docs-arks.build-0a66c2" alt="Docs" /></a>
  <a href="https://github.com/apps/arks-build"><img src="https://img.shields.io/badge/GitHub%20App-Arks%20Build-24292f" alt="Arks Build GitHub App" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0%20OR%20MIT-blue" alt="License" /></a>
  <img src="https://img.shields.io/badge/rust-1.89%2B-orange" alt="Rust 1.89+" />
</p>

---

When tens to hundreds of sessions (agents, orchestrators, or developers) commit, check out, merge, or move worktrees at once, stock Git's revision contention becomes the bottleneck. **arks** keeps the **same `.git` directory on disk** and a **symmetric CLI**, so you can adopt via `alias git=arks` (or `arks shim install`) while keeping stock Git fully interoperable.

Compatibility with documented Git formats and commands comes first. Clean-room timings exist as evidence ([Performance](docs/performance.md)); this README does not market a blanket "faster than Git" slogan.

> **Runtime vs verification:** End users run the single native `arks` binary. Docker clean-room compose is for maintainer verification of compatibility and timing claims, not the end-user install path.
>
> **Honesty:** Every verified claim below links to a clean-room receipt. Unimplemented or out-of-scope surfaces fail closed and are documented in [Completeness](docs/completion.md) and [Limits](docs/limits.md).

## Quick Install & Quick Start

Install the single `arks` binary (Linux, macOS, or Windows):

```bash
# Linux / macOS (verifies SHA256SUMS automatically)
curl -fsSL https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.sh | bash
arks doctor
```

```powershell
# Windows (PowerShell; verifies SHA256SUMS automatically)
irm https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.ps1 | iex
```

Or install from Homebrew, Scoop, Nix, container registry, or any of the four live language registries:

```bash
brew install modootoday/tap/arks                                      # Homebrew (macOS / Linux)
scoop bucket add modootoday https://github.com/modootoday/scoop-bucket && scoop install modootoday/arks  # Scoop (Windows)
nix run github:modootoday/arks -- --version                           # Nix Flake (Linux / macOS)
cargo install arks                                                    # crates.io (Rust 1.89+)
pip install arks-cli                                                  # PyPI (8 binary wheels, Production/Stable)
npm install -g @modootoday/arks                                       # npm (or: npx @modootoday/arks)
gem install arks                                                      # RubyGems (7 platform gems)
docker pull ghcr.io/modootoday/arks:latest                            # Multi-arch server image (amd64 / arm64)
```

Prebuilt release archives (`SHA256SUMS`, CycloneDX 1.5 SBOMs, Homebrew/Scoop/AUR packaging recipes, and GitHub build provenance attestations) ship on [GitHub Releases](https://github.com/modootoday/arks/releases) (8 universal targets: Linux `x86_64`/`arm64` glibc & static musl, macOS `arm64`/`x86_64`, Windows `x86_64`/`arm64`). Or build from source (Rust edition 2024, MSRV **1.89+**):

```bash
git clone https://github.com/modootoday/arks.git
cd arks
cargo build -p arks --release
```

Run everyday Git commands directly on a standard `.git` repository:

```bash
arks init my-repo
cd my-repo
echo "hello" > README.md
arks add README.md
arks commit -m "Initial commit"
arks status
arks log
```

Adopt as a drop-in replacement with shell aliases or PATH shims:

```bash
alias git=arks
alias gh=arks          # optional forge-client peer
# Or install non-interactive PATH shims:
arks shim install
```

More onboarding steps and remote migration (`arks migrate --from-url`): [Quickstart & Migration](docs/quickstart-migration.md) and [Getting started](docs/getting-started.md).

## Architecture

One binary (`arks`) groups the **arks** product family (`1.x` GA `v1.3.10` live) — **Arks Core** (Git-symmetric CLI + leases on standard `.git`), **Arks Serve** (single-process self-hosted forge), **Arks Build** ([GitHub App](https://github.com/apps/arks-build) for PR Lease Guard & `.arks-app.toml` policy checks), **Arks Hub** (flat `gh`-parity forge client), and **Arks Daemon** (`git://` daemon parity) — plus opt-in **Arks Kinetic** dual-plane stacks, single-path virtual lanes (`arks lane`), `ChangeUid`-tracked `arks bookmark`, unified `worktree`/`ws`, and `--share-cache` on the `2.x` release line (`v2.1.0`). Product paths **never** spawn `git` or `gh`.

```mermaid
flowchart LR
    U[Developer / Agent Session] --> B["Single binary: arks"]
    B -->|Arks Core · git personality| P1["Arks Core<br/>add, commit, merge, rebase, leases..."]
    B -->|Arks Hub · gh personality| P2["Arks Hub<br/>pr, issue, auth, release, actions..."]
    B -->|Arks Serve| P3["Arks Serve<br/>HTTP + SSH + REST API + Web UI"]
    B -->|Arks Daemon| P4["Arks Daemon<br/>git:// protocol server (git-daemon parity)"]
    P1 --> G[("Standard .git on disk<br/>+ leases / ref-shard / shared-index")]
    P3 --> G
    P4 --> G
    G <-->|100% interoperable| SG["Stock Git"]
```

## Why arks

| Challenge | How arks responds |
|-----------|-------------------|
| Multi-agent / multi-session contention on one repo | **Arks Core** native Rust engine with scoped leases, batch-apply, worktree/ref-shard, and shared-index N-way support |
| Switching VCS tools breaks muscle memory and CI | Git-symmetric CLI (`git` / `gh` / `arks` personalities) adoptable via alias or PATH shim |
| Proprietary object stores break existing Git tooling | Standard filesystem `.git` object store; inspect or interop with stock `git` anytime |
| Self-hosting requires stitching separate services | Single-process **Arks Serve** (`arks serve`) with Smart HTTP, SSH, TLS, OpenAPI 3.1 REST API, OAuth 2.1/OIDC, and PWA SSR Web UI |
| Parallel PRs collide on hot files on GitHub | **Arks Build** ([GitHub App](https://github.com/apps/arks-build)) runs deterministic PR Lease Guard & `.arks-app.toml` checks with zero LLM cost |

**arks is not an agent framework.** It is the revision layer that multi-session environments share. Optional `arks agent …` is an explicit extension on the same binary, not the core product story.

## Verified Surface Summary

| Surface | Role | Verification Status |
|---------|------|---------------------|
| **Arks Core** | Native Git CLI, leases & shared-index | **185/185 CLI Verified (0 Partial)** · **1,852/1,852** Git 2.39.5 options · 1:1 exhaustive oracle · **19/19** journeys `0.17x–0.73x` · **22/24** 10k-monorepo scale workloads (`0.697x` geomean). Receipts: [zero-partial](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json) · [CLI oracle](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129075000-v1-7-0-cli-exhaustive-oracle/receipt.json) · [scale](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/report.md) |
| **Arks Serve** | Single-process Git HTTP, SSH, TLS & API | Smart HTTP, SSH, TLS, `SIGHUP`/mtime reload, Keep-Alive & TLS+SSH+LFS soaks (`fd_delta=0`), and local forge E2E clean-room verified ([Perf Round 2](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json) · [soak](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json) · [SSH](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031426-claimed-ssh) · [TLS](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233652-claimed-tls)). `v1.3.x` OpenAPI 3.1, RFC 9457/8288, `SIGTERM` drain, online backup/restore & LFS Locking: cross-OS CI + host probes (clean-room pending). |
| **Forge Web UI & Security** | Multi-repo SSR UI, RBAC, 2FA & LFS | `0/135` (`0/140` `v1.3.2`+) OSV CVEs, atomic `ForgeStoreTx` (68 write paths), `0` `.unwrap()`, 2FA, Device Flow, private `401` / archived `403`, and HMAC webhooks clean-room verified ([atomic store](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json) · [CVE-zero](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129034500-v1-3-0-cve-security-durability/receipt.json) · [enterprise](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128180000-v0-4-0-enterprise-cleanroom)). `v1.3.x` OAuth 2.1/OIDC, `sshsig`, 5-level RBAC, WCAG 2.2 AA & PWA: cross-OS CI + host probes (clean-room pending). |
| **Arks Build** | GitHub App (PR Lease Guard & policy gate) | Pure-Rust `.arks-app.toml` glob & policy core green in cross-OS CI ([Install on GitHub](https://github.com/apps/arks-build) · [Docs](docs/arks-build.md)); live GitHub.com checks are secrets-gated opt-in. |
| **Arks Hub** | Flat `gh`-peer forge client | **171/171 v1 rows verified** (`Missing=0`, `Deferred=0`), HTTPS remote client verified; out-of-scope groups fail closed with exit 2. |
| **Arks Daemon** | `git://` peer (`git-daemon` symmetry) | **37/37 Parity + 2 arks-only** (`Missing=0`) against stock Git 2.39.5 in Docker; ustar archive & POSIX syslog verified. |
| **Optional Agent** | `arks agent …` review / CEV extension | Docker OpenAI-compatible fixture E2E verified; HTTPS live vendor smoke is host-advisory. |

### Arks Serve quick start

```bash
# HTTP git wire only (opt out of SSH and forge modules):
arks serve --no-ssh --no-forge /path/to/repos

# Full self-hosted forge (HTTP + SSH + embedded Forge API & Web UI):
arks serve /path/to/repos
```

Prefer normative ports **22 / 80 / 443 / 9418** in production; **2222 / 8080** are demo/alternate defaults. See [Arks Serve](docs/self-host.md) and [Ports](docs/ports.md).

## Common Workflows

| Goal | Command |
|------|---------|
| Verify / repair environment | `arks doctor`, `arks doctor --fix`, `arks shim install` |
| Migrate a remote repository | `arks migrate --from-url <url>` |
| Arks Core: stage, commit, inspect | `arks add`, `arks commit -m "…"`, `arks status`, `arks log`, `arks diff` |
| Arks Core: branch, merge, replay | `arks switch`, `arks branch`, `arks merge`, `arks replay` |
| Arks Core: remotes & partial clone | `arks clone --depth 1`, `arks fetch`, `arks pull`, `arks push` |
| Sign & verify (SSH / OpenPGP / X.509) | `arks commit -S`, `arks tag -s`, `arks verify-commit`, `arks verify-tag` |
| Arks Hub (forge client) | `arks pr list`, `arks issue list`, `arks auth status` |
| Built-in Agent Skills (stacked PRs, parallel lanes, Change-Id, merge order) | `arks agent skills install --scope user` (or `npx skills add modootoday/arks`), `arks agent skills list`, `arks agent skills doctor` |
| Arks Kinetic (`2.x` opt-in virtual lanes, bookmarks & CoW workspaces) | `arks kinetic enable`, `arks lane create/assign/commit/push`, `arks bookmark`, `arks worktree add`, `arks ws spawn --cow --share-cache` |

Add the Priority-0 `arks` rule (`git`/`gh` fallback) to `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, or `.cursor/rules` so every coding session applies all 4 skills automatically: [Built-in Agent Skills](docs/agent-skills.md#activate-in-every-session-always-on-rules).
Full reference: [Workflows](docs/workflows.md), [Built-in Agent Skills](docs/agent-skills.md), or run `arks --help`.

## Performance & Resilience (Evidence, Not Slogans)

Clean-room Docker verification compared stock Git **2.39.5** to release `arks` on a 19-journey contention suite alongside cgroup-capped Docker overload, 10k-monorepo, endurance soak, and chaos runs (`--cpus=1.5`, `--memory=512m`). Read measurements as scoped receipts, not blanket speed marketing:

| Target | Result | Receipts |
|--------|--------|----------|
| Broad contention bar (`≤ 0.8×` wall-clock) | **19/19 journeys** | [Measurement `c1b0b24`](.spec/evidence/20261110003836-g19-remeasure-c1b0b24/) · [Baseline](.spec/evidence/20261109090000-m17-exit-g19-measured-19/) |
| Strict bar (`≤ 0.5×` wall-clock) | **19/19** (sole Docker hardlink run) | [19/19 receipt](.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19/) · [Archival 8/8](.spec/evidence/20261110142500-g19-remeasure-pf5-8of8/) |
| Overload, 10k monorepo, soak & chaos | **6/6 suites PASS · 0 open findings** (`0.0 kB` RSS growth, `fd_delta=0`, `0` lost updates across 46,898 soak reqs) | [Final 6/6 receipt](.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/) · [Stress & resilience](docs/resilience.md) |

Charts and methodology: [Performance](docs/performance.md) and [Stress & resilience](docs/resilience.md). Prefer ratios over raw milliseconds across receipts. Host-only timings are advisory.

## Limits (What Is Not Claimed)

- **No Tcl/Tk desktop GUI embeds or unrelated tools:** `arks gitk` (3-pane terminal TUI + `--web` SVG graph viewer) and `arks gui` / `citool` run natively without Tcl/Tk; `scalar` and `arks host-env` remain out of scope.
- **Standard `.git` object store only:** CELIR was not adopted and is withdrawn from the Cargo workspace.
- **Platform-specific forge extensions fail closed:** GitHub-proprietary CLI groups (`codespace`, `copilot`, `extension`) exit 2 rather than pretending to work.
- **Honest boundaries:** Absolute SHA-1 collision immunity is impossible (collision detect-and-refuse is verified); multi-device cloud-sync over `.git` is unsupported; live third-party forge latency SLOs without secrets remain unmeasured (honest SKIP).

Full details: [Limits](docs/limits.md) and [Git vs arks](docs/git-vs-arks.md).

## Documentation

Interactive documentation site: **[https://arks.build/](https://arks.build/)**

| Pillar | Pages |
|--------|-------|
| **Start** | [Overview](docs/overview.md) · [Install & setup](docs/install.md) · [Getting started](docs/getting-started.md) · [Quickstart & migration](docs/quickstart-migration.md) · [Workflows](docs/workflows.md) |
| **Core** | [CLI personality](docs/cli-personality.md) · [Alias `git` → `arks`](docs/alias-git-arks.md) · [Concurrent sessions](docs/concurrent-sessions.md) · [Reftable & native LFS](docs/storage-and-lfs.md) · [History & maintenance](docs/history-and-maintenance.md) · [Arks Daemon](docs/daemon.md) |
| **Kinetic** | [Arks Kinetic](docs/kinetic.md) · [Workspaces & scale](docs/kinetic-workspaces.md) · [Stacks, `push --onto` & UI](docs/kinetic-forge-ui.md) · [Agent swarms](docs/kinetic-swarm.md) · [From Git / jj / Sapling](docs/migrating-from-jj-sapling.md) |
| **Serve** | [Arks Serve](docs/self-host.md) · [Forge Web UI](docs/forge-web-ui.md) · [Forge security & auth](docs/forge-security.md) · [REST API & OpenAPI](docs/rest-api.md) · [Operations & deploy](docs/operations.md) · [Ports](docs/ports.md) · [Forge scale](docs/forge-scale.md) |
| **Build** | [Arks Build overview](docs/arks-build.md) · [Lease Guard & Policy Gate](docs/arks-build-policy.md) · [CLI & Checks API](docs/arks-build-cli.md) · [BYO Webhook Server](docs/arks-build-server.md) · [Install on GitHub](https://github.com/apps/arks-build) |
| **Hub & Agent** | [Arks Hub](docs/arks-hub.md) · [Actions & local CI](docs/actions-ci.md) · [Arks Agent](docs/agent.md) · [Agent skills](docs/agent-skills.md) |
| **Honesty** | [Completeness](docs/completion.md) · [Git vs arks](docs/git-vs-arks.md) · [Performance](docs/performance.md) · [Stress & resilience](docs/resilience.md) · [Limits](docs/limits.md) · [Release channels](docs/release.md) · [Contribute](docs/contribute.md) |

Maintainer specifications, clean-room matrices, and agent routing live under [`.spec/`](.spec/), [`verify/`](verify/), and [`AGENTS.md`](AGENTS.md).

## Contributing, License & Security

- **Contributing:** Bug reports and pull requests are welcome (`main` for docs/control plane, `v1.0` for `1.x` GA LTS fixes, `v2.0` for next-major work). See [CONTRIBUTING.md](CONTRIBUTING.md), [docs/contribute.md](docs/contribute.md), and [Release channels](docs/release.md).
- **License:** Dual-licensed under **Apache-2.0 OR MIT** ([`LICENSE`](LICENSE), [`LICENSE-APACHE`](LICENSE-APACHE), [`LICENSE-MIT`](LICENSE-MIT)).
- **Security:** Report vulnerabilities privately via GitHub Security Advisories for coordinated multi-line remediation across `main`, `v1.0`, and `v2.0`. See [`SECURITY.md`](SECURITY.md).
