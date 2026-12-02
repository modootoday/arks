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
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0%20OR%20MIT-blue" alt="License" /></a>
  <img src="https://img.shields.io/badge/rust-1.88%2B-orange" alt="Rust 1.88+" />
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
cargo install arks                                                    # crates.io (Rust 1.88+)
pip install arks-cli                                                  # PyPI (8 binary wheels, Production/Stable)
npm install -g @modootoday/arks                                       # npm (or: npx @modootoday/arks)
gem install arks                                                      # RubyGems (7 platform gems)
docker pull ghcr.io/modootoday/arks:latest                            # Multi-arch server image (amd64 / arm64)
```

Prebuilt release archives (`SHA256SUMS`, CycloneDX 1.5 SBOMs, Homebrew/Scoop/AUR packaging recipes, and GitHub build provenance attestations) ship on [GitHub Releases](https://github.com/modootoday/arks/releases) (8 universal targets: Linux `x86_64`/`arm64` glibc & static musl, macOS `arm64`/`x86_64`, Windows `x86_64`/`arm64`). Or build from source (Rust edition 2024, MSRV **1.88+**):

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

One binary (`arks`) groups four `1.x` GA (`v1.3.6` live) capabilities under the **arks** family — **Arks Core** (Git-symmetric CLI + scoped leases + shared-index on standard `.git`), **Arks Hub** (flat `gh`-parity forge client), **Arks Serve** (single-process self-hosted forge), and **Arks Daemon** (`git://` daemon parity) — with opt-in **Arks Kinetic** dual-plane stacks on the `v2.0` branch. Product paths **never** spawn `git` or `gh`.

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
| Multi-agent / multi-session orchestration contends on one repository | **Arks Core** native Rust engine with scoped leases, batch-apply, worktree/ref-shard, and shared-index N-way support |
| Switching VCS tools breaks muscle memory and CI scripts | Git-symmetric CLI (`git` / `gh` / `arks` personalities) adoptable via alias or PATH shim |
| Proprietary object stores break existing Git tooling | Standard filesystem `.git` object store; inspect or interop with stock `git` anytime |
| Self-hosting requires stitching together separate services | Single-process **Arks Serve** (`arks serve`) with Smart HTTP, SSH, TLS, OpenAPI 3.1 REST API, OAuth 2.1/OIDC, and embedded PWA SSR Web UI |

**arks is not an agent framework.** It is the revision layer that multi-session environments share. Optional `arks agent …` is an explicit extension on the same binary, not the core product story.

## Verified Surface Summary

| Surface | Role | Clean-Room Verification Status |
|---------|------|--------------------------------|
| **Arks Core** (`git` / `arks` personalities) | Native Git engine, scoped leases, shared-index & argv symmetry | **185/185 CLI commands Verified (0 Partial)** ([zero-partial receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json)); **1,852/1,852** pin-2.39.5 options accepted, **4,446/4,549** flag-corpus lines identical (**0 unreasoned**, [pre-release receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128052500-final-pre-release-receipt)); 1:1 stock-Git exhaustive oracle (symlinks `120000`, `porcelain=v2` unmerged `u`, `--git-dir`/`--work-tree`, unborn `HEAD`, plumbing stdin; [CLI oracle](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129075000-v1-7-0-cli-exhaustive-oracle/receipt.json)); **19/19** journeys faster than stock Git 2.39.5 (`0.17x–0.73x`, [Perf Round 1](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json) · [Perf Round 2](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)); **22/24** `v1.3.0` 10k-monorepo & deep-history scale workloads `≤ 1.00x` Git 2.43.0 (**`0.697x`** geomean, `0.98x` pack size, `21.9 MiB` peak RSS; [scale report](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/report.md)) |
| **Arks Serve** (`arks serve`) | Single-process Git HTTP + SSH + TLS + Forge API | HTTP git wire, in-process SSH, in-process TLS, zero-downtime `SIGHUP`/mtime config reload, `(mtime, len)`-validated `ForgeStore` `RwLock` cache (256 concurrent reads + 16 interleaved writes), `TCP_NODELAY`, pre-spawn `503` cap, bounded HTTP/1.1 Keep-Alive (64 req/conn, 256-request soak `fd_delta=0`), gzip bomb `413` cap, all-in-one TLS+SSH+LFS 128-request soak (`fd_delta=0`), and local forge-in-serve E2E verified ([Perf Round 2](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json), [Perf Round 1](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json), [soak receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json), [self-host receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111011425-self-host-forge-e2e), [SSH receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031426-claimed-ssh), [TLS receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233652-claimed-tls)); `v1.3.x` additions (OpenAPI 3.1, RFC 9457/8288, `SIGTERM` drain, `/livez`+`/readyz`, online `backup`/`restore`, Git LFS Locking) covered by cross-OS CI and live host probes (clean-room receipts pending) |
| **Embedded Forge Web UI & Security** | Multi-repo SSR Web UI, REST APIs, RBAC, 2FA, LFS | Hardened Web UI (`0/135` OSV/RustSec CVEs on `v1.3.0`, `0/140` on `v1.3.2`+, atomic `ForgeStoreTx` across 68 write paths / 60-thread stress, 32-thread `arks-lease`/`arks-object` & 16-thread LFS unique atomic temp writes, `0` production `.unwrap()`, `/healthz`, `/metrics`, HSTS, PBKDF2/CSRF/RBAC, 2FA, OAuth Device Flow auth/CSRF anti-impersonation, `ARKS_DISABLE_REGISTRATION`, global logout revocation, private-repo `401`, HTTP/REST/SSH/LFS archived `403`, SSRF-guarded webhooks, Actions/leases APIs) verified in Docker ([atomic store](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json) · [CVE-zero & security](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129034500-v1-3-0-cve-security-durability/receipt.json) · [OAuth device auth](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129041500-v1-4-0-oauth-device-auth-ci/receipt.json) · [enterprise](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128180000-v0-4-0-enterprise-cleanroom) · [hardening](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128190000-v0-5-0-hardening-cleanroom)); `v1.3.x` additions (OIDC RP/Provider, OAuth 2.1 AS, `sshsig` verification, 5-level repo RBAC, Lucide sprite, WCAG 2.2 AA, PWA) covered by cross-OS CI and live host probes (clean-room receipts pending) |
| **Arks Daemon** (`arks daemon`) | `git://` peer (`git-daemon` symmetry) | **37/37 Parity + 2 arks-only, Missing=0** against stock `git 2.39.5` in Docker (Windows CI-tested); byte-identical ustar archive and POSIX syslog verified |
| **Arks Hub** (`arks pr` / `issue` / `auth` …) | Flat `gh`-peer forge client (never spawns `gh`) | **171/171 v1 rows verified, Missing=0, Deferred=0** (Docker re-receipt + 6/12-agent concurrent local-forge receipt); HTTPS remote client verified; out-of-scope groups fail closed with exit 2 |
| **Optional Agent (`arks agent …`)** | Review / CEV extension | Docker OpenAI-compatible fixture E2E verified; plain-HTTP smokes are diagnostics; HTTPS TLS client + live vendor smoke (host-advisory) |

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
| Built-in Agent Skills (stacked PRs, parallel lanes, Change-Id, merge order) | `arks agent skills install` (or `npx skills add modootoday/arks`), `arks agent skills list`, `arks agent skills doctor` |

Full reference: [Workflows](docs/workflows.md), [Built-in Agent Skills](docs/agent-skills.md), or run `arks --help`.

## Performance & Resilience (Evidence, Not Slogans)

Clean-room Docker verification compared stock Git **2.39.5** to release `arks` on a 19-journey contention suite, complemented by cgroup-capped Docker overload, 10k-monorepo, endurance soak, and chaos stress runs (`--cpus=1.5`, `--memory=512m`, `--ulimit nofile=1024:1024`). Read timings and stress measurements as scoped receipts, not as blanket speed marketing:

| Target | Result | Clean-Room / Stress Receipts |
|--------|--------|------------------------------|
| ≤0.8× median wall-clock across all 19 journeys | **19/19** | [Measurement `c1b0b24`](.spec/evidence/20261110003836-g19-remeasure-c1b0b24/) · [Baseline receipt](.spec/evidence/20261109090000-m17-exit-g19-measured-19/) |
| Aggressive ≤0.5× median wall-clock | **19/19** (sole Docker hardlink run) | [19/19 receipt](.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19/) · [Prior partial](.spec/evidence/20261111003444-u-ladder-partial-gap-close/) · [Archival 8/8](.spec/evidence/20261110142500-g19-remeasure-pf5-8of8/) |
| Overload, 10k monorepo, soak & chaos (Docker cgroup) | **6/6 suites PASS · 0 open findings** (100-agent worktree+lease **100%** / `71.0 c/s` vs shared Git **4%**; 5× cap `1,090/1,090` `503 Retry-After: 1` + **48/48** Slowloris `408`; 340-client Forge `0` lost updates; 10,002-file monorepo `< 64 MiB` RSS / `diff --stat` `0.91×` Git; `SIGKILL`×3 `orphan_tmps=0` / `ENOSPC` / `RLIMIT_NOFILE=128` `EMFILE` survival / `SIGHUP`×10 `5,623/5,623` 200; 5m mixed soak **46,898/46,898** 200, **`0.0 kB` RSS growth**, `p95: 1.52→1.18ms`, `fd_delta=0`) | [Final 6/6 receipt](.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/) · [v1.2.0 baseline](.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/) · [Stress & resilience](docs/resilience.md) |

Charts and methodology: [Performance](docs/performance.md) and [Stress & resilience](docs/resilience.md). Prefer ratios over raw milliseconds across receipts. Host-only timings are advisory.

## Limits (What Is Not Claimed)

- **No GUI embeds or unrelated tools:** `gitk` / `git-gui` hand off externally; `scalar` and `arks host-env` are out of scope.
- **Standard `.git` object store only:** CELIR was not adopted and is withdrawn from the Cargo workspace.
- **Platform-specific forge extensions fail closed:** GitHub-proprietary CLI groups (`codespace`, `copilot`, `extension`) exit 2 rather than pretending to work.
- **Honest boundaries:** Absolute SHA-1 collision immunity is impossible (collision detect-and-refuse is verified); multi-device cloud-sync over `.git` is unsupported; live third-party forge latency SLOs without secrets remain unmeasured (honest SKIP).

Full details: [Limits](docs/limits.md) and [Git vs arks](docs/git-vs-arks.md).

## Documentation

Interactive documentation site: **[https://arks.build/](https://arks.build/)**

| Section | Pages |
|---------|-------|
| **Get Started** | [Overview](docs/overview.md) · [Install & setup](docs/install.md) · [Getting started](docs/getting-started.md) · [Quickstart & Migration](docs/quickstart-migration.md) · [Workflows](docs/workflows.md) |
| **Guides** | [Concurrent sessions](docs/concurrent-sessions.md) · [Alias `git` → `arks`](docs/alias-git-arks.md) · [Reftable & native LFS](docs/storage-and-lfs.md) · [History & maintenance](docs/history-and-maintenance.md) · [Arks Serve (self-host)](docs/self-host.md) · [Forge Web UI](docs/forge-web-ui.md) · [Forge security & auth](docs/forge-security.md) · [Arks Hub (forge client)](docs/arks-hub.md) · [Actions & local CI](docs/actions-ci.md) · [Agent](docs/agent.md) · [Agent skills](docs/agent-skills.md) |
| **Reference** | [CLI personality](docs/cli-personality.md) · [REST API reference](docs/rest-api.md) · [Operations & deploy](docs/operations.md) · [Ports](docs/ports.md) · [Arks Daemon](docs/daemon.md) · [Release channels](docs/release.md) · [Forge scale](docs/forge-scale.md) |
| **Honesty & Benchmarks** | [Completeness](docs/completion.md) · [Git vs arks](docs/git-vs-arks.md) · [Performance](docs/performance.md) · [Stress & resilience](docs/resilience.md) · [Limits](docs/limits.md) |

Maintainer specifications, clean-room matrices, and agent routing live under [`.spec/`](.spec/), [`verify/`](verify/), and [`AGENTS.md`](AGENTS.md).

## Contributing, License & Security

- **Contributing:** Bug reports and pull requests are welcome (`main` for docs/control plane, `v1.0` for `1.x` GA LTS fixes, `v2.0` for next-major work). See [CONTRIBUTING.md](CONTRIBUTING.md), [docs/contribute.md](docs/contribute.md), and [Release channels](docs/release.md).
- **License:** Dual-licensed under **Apache-2.0 OR MIT** ([`LICENSE`](LICENSE), [`LICENSE-APACHE`](LICENSE-APACHE), [`LICENSE-MIT`](LICENSE-MIT)).
- **Security:** Report vulnerabilities privately via GitHub Security Advisories for coordinated multi-line remediation across `main`, `v1.0`, and `v2.0`. See [`SECURITY.md`](SECURITY.md).
