<p align="center">
  <img src="docs/assets/icons/arks-icon.svg" alt="arks logo" width="88" height="88" />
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

One binary (`arks`) serves three CLI personalities, shares standard filesystem `.git` repositories with stock Git, optionally enables **Kinetic Mode (`v2.0`)** on an isolated `.git/arks/v2/` sidecar plane, and hosts an independent self-hosted forge (`arks serve`, including Zero-Node `arks ui`) or `git://` daemon (`arks daemon`). Product paths **never** spawn `git` or `gh`.

```mermaid
flowchart LR
    U[Developer / Agent Swarm] --> B["Single binary: arks (20 default crates)"]
    B -->|git personality| P1["Git-symmetric CLI<br/>add, commit, merge, rebase, clone..."]
    B -->|gh personality| P2["Forge client<br/>pr, issue, auth, release, actions..."]
    B -->|arks Kinetic Mode| P5["Kinetic workflows & agents<br/>sl, absorb, undo, ws, stack, ui, sandbox, swarm"]
    B -->|arks serve| P3["Self-hosted forge<br/>HTTP + SSH + TLS + REST/Kinetic API + Web UI"]
    B -->|arks daemon| P4["git:// protocol server<br/>git-daemon parity"]
    P1 --> G[("Standard .git on disk<br/>+ leases / ref-shard / shared-index")]
    P3 --> G
    P4 --> G
    P5 --> G
    P5 -.->|isolated sidecar| K[(".git/arks/v2/<br/>kmeta · conflicts · K-Journal · attestations")]
    G <-->|100% git fsck pure| SG["Stock Git"]
```

## Why arks

| Challenge | How arks responds |
|-----------|-------------------|
| Multi-agent / multi-session orchestration contends on one repository | Native Rust engine with product leases, batch-apply, worktree/ref-shard, shared-index N-way, plus Kinetic Mode 100-agent in-memory/CoW workspaces (`arks ws`) and server-side atomic `push --onto` |
| Switching VCS tools breaks muscle memory and CI scripts | Git-symmetric CLI (`git` / `gh` / `arks` personalities) adoptable via alias or PATH shim, with opt-in Kinetic Mode (`arks kinetic enable`) keeping `git`/`gh` personalities 100% isolated |
| Proprietary object stores or `.jjconflict-*` trees break existing Git tooling | Dual-plane architecture keeps standard filesystem `.git` 100% stock `git fsck --full --strict` pure while isolating Kinetic metadata under `.git/arks/v2/` |
| Self-hosting requires stitching together separate services and Node.js runtimes | Single-process `arks serve` umbrella with Smart HTTP, SSH, TLS, REST/Kinetic APIs, and strict-CSP Zero-Node SSR Web UI + interactive `arks ui` graph |

**arks is not an agent framework.** It is the deterministic revision layer that multi-session and autonomous agent environments share. Optional `arks agent …` is an explicit LLM review extension on the same binary, separate from core revision primitives.

## Verified Surface Summary

| Surface | Role | Clean-Room Verification Status |
|---------|------|--------------------------------|
| **Git CLI & Personalities** (`git` / `gh` / `arks`) | Native Git engine + argv/exit-code symmetry | **185/185 CLI commands Verified (0 Partial)** ([zero-partial receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json)); **1,852/1,852** pin-2.39.5 options accepted, **4,446/4,549** flag-corpus lines identical (**0 unreasoned**, [pre-release receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128052500-final-pre-release-receipt)); 1:1 stock-Git exhaustive oracle (symlinks `120000`, `porcelain=v2` unmerged `u`, `--git-dir`/`--work-tree`, unborn `HEAD`, plumbing stdin; [CLI oracle](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129075000-v1-7-0-cli-exhaustive-oracle/receipt.json)); **19/19** journeys faster than stock Git 2.39.5 (`0.17x–0.73x`, [Perf Round 1](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json) · [Perf Round 2](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)); **22/24** `v1.3.0` 10k-monorepo & deep-history scale workloads `≤ 1.00x` Git 2.43.0 (**`0.697x`** geomean, `0.98x` pack size, `21.9 MiB` peak RSS; [scale report](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129201620-v1-2-0-scale-bench-final/report.md)) |
| **Kinetic Mode (`v2.0`, opt-in)** | Dual-plane `.git` stacks, undo, workspaces, `push --onto`, `arks ui`, swarms | **10/10 Docker clean-room suites PASS (`0` v1.x regressions, `0/140` OSV CVEs, `0` IP/license violations):** 1,000-op dual-plane `git fsck --full --strict` (`0` errors, `0` tree leaks), 64-process lock-free `K-Journal` MVCC storm (`0` lost ops), 100 concurrent agent workspaces on 50k files (`0` leaks), 100k-commit `K-DAG` / 20k queries, 32-agent atomic `push --onto` (**32/32** first-attempt / `0` rejects), Zero-Node `arks ui` (`0` DAST findings, `fd_delta=0`), and 24-agent autonomous swarm (`12` sandboxes + `12` headless cloud API, `24/24` SHA-256 attested; [integrated prerelease receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) · [Kinetic Mode](docs/kinetic.md)) |
| **Self-Host (`arks serve`)** | Single-process Git HTTP + SSH + TLS + Forge & Kinetic API | HTTP git wire, in-process SSH, in-process TLS, zero-downtime `SIGHUP`/mtime config reload, `(mtime, len)`-validated `ForgeStore` `RwLock` cache (256 concurrent reads + 16 interleaved writes), `TCP_NODELAY`, pre-spawn `503` cap, bounded HTTP/1.1 Keep-Alive (64 req/conn, 256-request soak `fd_delta=0`), gzip bomb `413` cap, all-in-one TLS+SSH+LFS 128-request soak (`fd_delta=0`), and local forge-in-serve E2E verified ([Perf Round 2](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json), [Perf Round 1](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json), [soak receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json), [self-host receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111011425-self-host-forge-e2e), [SSH receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031426-claimed-ssh), [TLS receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233652-claimed-tls)) |
| **Embedded Forge & Kinetic Web UI** | Multi-repo SSR Web UI, `/graph`, `/stacks`, `/agents/topology`, RBAC, 2FA, LFS | Hardened Web UI (`0/140` OSV/RustSec CVEs via `dalek 3.0`, atomic `ForgeStoreTx` across 68 write paths / 60-thread stress, 32-thread `arks-lease`/`arks-object` & 16-thread LFS unique atomic temp writes, `0` production `.unwrap()`, `/healthz`, `/metrics`, HSTS, PBKDF2/CSRF/RBAC, 2FA, OAuth Device Flow auth/CSRF anti-impersonation, `ARKS_DISABLE_REGISTRATION`, global logout revocation, private-repo `401`, HTTP/REST/SSH/LFS archived `403`, SSRF-guarded webhooks, Actions/leases/Kinetic APIs) verified in Docker ([integrated prerelease](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) · [UI security receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129175500-v200-g47-stacked-pr-and-ui-security/receipt.json) · [atomic store](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json) · [CVE-zero & security](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129034500-v1-3-0-cve-security-durability/receipt.json)) |
| **Daemon (`arks daemon`)** | `git://` peer (`git-daemon` symmetry) | **37/37 Parity + 2 arks-only, Missing=0** against stock `git 2.39.5` in Docker (Windows CI-tested); byte-identical ustar archive and POSIX syslog verified |
| **Forge Client (`arks pr` / `issue` / `auth` …)** | Flat `gh`-peer client (never spawns `gh`) | **171/171 v1 rows verified, Missing=0, Deferred=0** (Docker re-receipt + 6/12-agent concurrent local-forge receipt); HTTPS remote client verified; out-of-scope groups fail closed with exit 2 |
| **Optional Agent (`arks agent …`)** | Review / CEV extension | Docker OpenAI-compatible fixture E2E verified; plain-HTTP smokes are diagnostics; HTTPS TLS client + live vendor smoke (host-advisory) |

### Self-host quick start

```bash
# HTTP git wire only (opt out of SSH and forge modules):
arks serve --no-ssh --no-forge /path/to/repos

# Full self-hosted forge (HTTP + SSH + embedded Forge & Kinetic API + Web UI):
arks serve /path/to/repos

# Local interactive Kinetic Graph UI (single binary, zero Node.js):
arks ui
```

Prefer normative ports **22 / 80 / 443 / 9418** in production; **2222 / 8080** are demo/alternate defaults. See [Self-host](docs/self-host.md) and [Ports](docs/ports.md).

## Common Workflows

| Goal | Command |
|------|---------|
| Verify / repair environment | `arks doctor`, `arks doctor --fix`, `arks shim install` |
| Migrate a remote repository | `arks migrate --from-url <url>` |
| Stage, commit, inspect | `arks add`, `arks commit -m "…"`, `arks status`, `arks log`, `arks diff` |
| Branch, merge, replay | `arks switch`, `arks branch`, `arks merge`, `arks replay` |
| Remotes & shallow/partial clone | `arks clone --depth 1`, `arks fetch`, `arks pull`, `arks push` |
| Sign & verify (SSH / OpenPGP / X.509) | `arks commit -S`, `arks tag -s`, `arks verify-commit`, `arks verify-tag` |
| Forge client | `arks pr list`, `arks issue list`, `arks auth status` |
| Kinetic Mode stacks & undo (`v2.0`) | `arks kinetic enable`, `arks sl --live`, `arks draft -m "…"`, `arks absorb`, `arks undo --preview`, `arks revset 'draft()'` |
| Multi-agent workspaces & swarms (`v2.0`) | `arks ws spawn a1 --in-memory`, `arks push origin --onto main`, `arks stack submit --trunk main`, `arks sandbox fork --count 4 --in-memory`, `arks swarm integrate … --onto main`, `arks ui` |

Full reference: [Workflows](docs/workflows.md), [Kinetic Mode](docs/kinetic.md), or run `arks --help`.

## Performance & Resilience (Evidence, Not Slogans)

Clean-room Docker verification compared stock Git **2.39.5** to release `arks` on a 19-journey contention suite, complemented by cgroup-capped Docker overload, 10k-monorepo, endurance soak, chaos stress runs (`--cpus=1.5`, `--memory=512m`, `--ulimit nofile=1024:1024`), and `v2.0` Kinetic scale suites. Read timings and stress measurements as scoped receipts, not as blanket speed marketing:

| Target | Result | Clean-Room / Stress Receipts |
|--------|--------|------------------------------|
| ≤0.8× median wall-clock across all 19 journeys | **19/19** | [Measurement `c1b0b24`](.spec/evidence/20261110003836-g19-remeasure-c1b0b24/) · [Baseline receipt](.spec/evidence/20261109090000-m17-exit-g19-measured-19/) |
| Aggressive ≤0.5× median wall-clock | **19/19** (sole Docker hardlink run) | [19/19 receipt](.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19/) · [Prior partial](.spec/evidence/20261111003444-u-ladder-partial-gap-close/) · [Archival 8/8](.spec/evidence/20261110142500-g19-remeasure-pf5-8of8/) |
| Overload, 10k monorepo, soak & chaos (Docker cgroup) | **6/6 suites PASS · 0 open findings** (100-agent worktree+lease **100%** / `71.0 c/s` vs shared Git **4%**; 5× cap `1,090/1,090` `503 Retry-After: 1` + **48/48** Slowloris `408`; 340-client Forge `0` lost updates; 10,002-file monorepo `< 64 MiB` RSS / `diff --stat` `0.91×` Git; `SIGKILL`×3 `orphan_tmps=0` / `ENOSPC` / `RLIMIT_NOFILE=128` `EMFILE` survival / `SIGHUP`×10 `5,623/5,623` 200; 5m mixed soak **46,898/46,898** 200, **`0.0 kB` RSS growth**, `p95: 1.52→1.18ms`, `fd_delta=0`) | [Final 6/6 receipt](.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/) · [v1.2.0 baseline](.spec/evidence/20261129150802-v1-2-0-stress-overload-baseline/) · [Stress & resilience](docs/resilience.md) |
| Kinetic Mode multi-agent scale (`v2.0`, Docker) | **100/100** isolated agent workspaces on 50k files (`0` leaks); **64** OS-process `K-Journal` MVCC storm (`0` lost ops); **32/32** concurrent `push --onto` first-attempt (`0` rejects); **24/24** autonomous swarm attested; **100k** `K-DAG` commits / 20k queries; **`0/140`** OSV CVEs | [Post-v1.3.0 integrated receipt](.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/) · [100-agent WS](.spec/evidence/20261129170000-v200-g44-100agent-workspace-scale/) · [32-agent push --onto](.spec/evidence/20261129172000-v200-g46-fabric-push-onto/) · [24-agent swarm](.spec/evidence/20261129182000-v200-g48-autonomous-swarm-e2e/) |

Charts and methodology: [Performance](docs/performance.md) and [Stress & resilience](docs/resilience.md). Prefer ratios over raw milliseconds across receipts. Host-only timings are advisory.

## Limits (What Is Not Claimed)

- **No desktop Tk GUI embeds or unrelated tools:** `gitk` / `git-gui` hand off externally (`arks ui` is a separate zero-Node browser UI); `scalar` and `arks host-env` are out of scope.
- **Standard `.git` object store only:** CELIR was not adopted and is withdrawn from the Cargo workspace. Kinetic Mode stores metadata under `.git/arks/v2/` while keeping `.git/objects` 100% stock Git.
- **Opt-in kernel VFS mount (`--features vfs`):** Container clean-room runners lack `/dev/fuse` (`dev_fuse_kernel_mount_available: false`); FUSE v7 framing and `VirtualTreeFs` projection are clean-room verified while kernel VFS mounts stay host-gated.
- **Platform-specific forge extensions fail closed:** GitHub-proprietary CLI groups (`codespace`, `copilot`, `extension`) exit 2 rather than pretending to work.
- **Honest boundaries:** Absolute SHA-1 collision immunity is impossible (collision detect-and-refuse is verified); multi-device cloud-sync over `.git` is unsupported; live third-party forge latency SLOs without secrets remain unmeasured (honest SKIP).

Full details: [Limits](docs/limits.md) and [Git vs arks](docs/git-vs-arks.md).

## Documentation

Interactive documentation site: **[https://arks.build/](https://arks.build/)**

| Section | Pages |
|---------|-------|
| **Get Started** | [Overview](docs/overview.md) · [Install & setup](docs/install.md) · [Getting started](docs/getting-started.md) · [Quickstart & Migration](docs/quickstart-migration.md) · [Workflows](docs/workflows.md) |
| **Kinetic Mode (`v2.0`)** | [Kinetic Mode overview](docs/kinetic.md) · [Workspaces & monorepo scale](docs/kinetic-workspaces.md) · [Stacks, `push --onto` & UI](docs/kinetic-forge-ui.md) · [Agent swarms & headless API](docs/kinetic-swarm.md) · [From Git / `jj` / Sapling](docs/migrating-from-jj-sapling.md) |
| **Guides** | [Concurrent sessions](docs/concurrent-sessions.md) · [Alias `git` → `arks`](docs/alias-git-arks.md) · [Reftable & native LFS](docs/storage-and-lfs.md) · [History & maintenance](docs/history-and-maintenance.md) · [Self-host](docs/self-host.md) · [Forge Web UI](docs/forge-web-ui.md) · [Forge security & auth](docs/forge-security.md) · [Forge client](docs/arks-hub.md) · [Actions & local CI](docs/actions-ci.md) · [Agent](docs/agent.md) |
| **Reference** | [CLI personality](docs/cli-personality.md) · [REST API reference](docs/rest-api.md) · [Operations & deploy](docs/operations.md) · [Ports](docs/ports.md) · [Daemon](docs/daemon.md) · [Release channels](docs/release.md) · [Forge scale](docs/forge-scale.md) |
| **Honesty & Benchmarks** | [Completeness](docs/completion.md) · [Git vs arks](docs/git-vs-arks.md) · [Performance](docs/performance.md) · [Stress & resilience](docs/resilience.md) · [Limits](docs/limits.md) |

Maintainer specifications, clean-room matrices, and agent routing live under [`.spec/`](.spec/), [`verify/`](verify/), and [`AGENTS.md`](AGENTS.md).

## Contributing, License & Security

- **Contributing:** Bug reports and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/contribute.md](docs/contribute.md).
- **License:** Dual-licensed under **Apache-2.0 OR MIT** ([`LICENSE`](LICENSE), [`LICENSE-APACHE`](LICENSE-APACHE), [`LICENSE-MIT`](LICENSE-MIT)).
- **Security:** Report vulnerabilities privately via GitHub Security Advisories. See [`SECURITY.md`](SECURITY.md).
