---
title: Git vs arks
description: Honest feature comparison between stock Git and arks, backed by clean-room receipts
nav_order: 65
sections:
  - how
  - core
  - remotes
  - signing
  - perf
  - non-goals
  - {c: cta, name: next}
---

# Git vs arks

Side-by-side comparison of stock **Git** and **arks**. Every **Verified** row is backed by Docker clean-room receipts in the repository; surfaces outside scope fail closed and are listed explicitly.

> [!NOTE]
> Authoritative maintainer ledgers live under `.spec/` (see the [production residual register](https://github.com/modootoday/arks/blob/main/.spec/sot/production-residual-register.sot.md) and [CLI surface](https://github.com/modootoday/arks/blob/main/.spec/sot/cli-surface.sot.md)). Clean-room Docker receipts prove verified claims; host CI alone is advisory.

## How to read status

| Label | Meaning |
|-------|---------|
| **Verified** | Proven in the Docker clean-room suite against stock Git 2.39.5 with committed receipts |
| **Partial / Advisory** | Implemented for a documented subset or host-tested only; unfinished flags fail closed |
| **Out of scope** | Intentionally excluded or handed off externally; fails closed without mutating the repo |
| **Owner policy** | Controlled by maintainer release or secrets policy rather than missing code |

## Core CLI and standard `.git`

| Area | Stock Git | arks | Status |
|------|-----------|------|--------|
| Native CLI on standard `.git` | Yes | Yes (in-engine Rust; never spawns `git` on product paths) | **Verified** |
| Everyday porcelain (`add`, `commit`, `status`, `log`, `branch`, `switch`, `merge`, `rebase`) | Yes | Yes across verified inventory | **Verified** |
| CLI option & flag symmetry (Git 2.39.5 pin) | Oracle | 1,852/1,852 options accepted; 4,446/4,549 flag-corpus lines identical (0 unreasoned diffs) | **Verified** |
| Edge-case 1:1 oracle (symlinks `120000`, `porcelain=v2` unmerged `u`, `--git-dir`/`--work-tree`, unborn `HEAD`, plumbing stdin) | Oracle | Byte-exact / exit-code parity across all 6 Docker clean-room oracle suites ([CLI oracle receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129075000-v1-7-0-cli-exhaustive-oracle/receipt.json)) | **Verified** |
| Drop-in alias & PATH shims (`git` / `gh` personalities) | N/A | `alias git=arks`, `arks shim install`, `ARKS_PERSONALITY=git\|gh` | **Verified** |
| Interactive workflows (`rebase -i`, `add -p`/`-i`/`-e`, `stash -p`, editor commit) | Yes | TTY + hunk `-p`, `-i` menu, `-e`, `stash -p`, plus scripted env fallback | **Verified** |
| History & repo ops (`replay`, `maintenance`, `subtree`, `replace`, `--bundle-uri`) | Yes | Supported including local + HTTP(S) bundle-uri and server v2 advertise | **Verified** |
| Reference backends (`files` and `reftable`) | Yes | `files ↔ reftable` round-trip verified by stock `git fsck` | **Verified** |
| Native Git LFS client and server | External `git-lfs` | Native LFS Batch/object client & `arks serve` LFS server with write/archive guards | **Verified** |
| Object integrity | SHA-1 + SHA-256 | `fsck` mismatch refuse, SHA-1 collision detect-and-refuse | **Verified** (collision immunity impossible) |
| SHA-256 repositories | Yes | `init --object-format=sha256`, `commit`, `checkout`, `merge`, `fetch` and `push` work. `reset --hard <commit>`, `clone <path>`, `worktree add`, `stash push` and `pull --rebase --autostash` fail; `reset --hard` may already have deleted files then. In 1.3.16 and 2.2.5 `gc`, `repack` and `maintenance run` delete objects that are in use. Use Git for these commands; `stash push` needs a recent Git (2.56.1 works, 2.43.0 does not) | Partial ([#1259](https://github.com/modootoday/arks/issues/1259)) |
| Server `proc-receive` hook | Yes | Advertise, divert, ok/ng + rewrite, concurrent lock | **Verified** |
| Desktop GUIs (`gitk`, `git-gui`) | Separate tools | External handoff refuse | **Out of scope** |
| `scalar` / cloud-sync `.git` | Companion / hazard | `scalar` refuses; cloud-sync over `.git` unsupported | **Out of scope** |

## Remotes, server, and forge

| Area | Stock Git | arks | Status |
|------|-----------|------|--------|
| Smart HTTP clone, fetch, push | Yes | Yes (with HTTP Basic auth and credential helpers) | **Verified** |
| SSH clone, fetch, push | Yes (OpenSSH) | Yes (OpenSSH client helper + in-process SSH server under `arks serve`) | **Verified** |
| `git://` client and daemon | `git-daemon` | Client + `arks daemon` (37/37 options parity, byte-identical archive, syslog) | **Verified** |
| Dumb HTTP push (WebDAV write subset) | Peer-dependent | LOCK/MKCOL/PUT/MOVE/DELETE, `:<ref>` delete, Apache `mod_dav` clean-room twin | **Verified** |
| `push --force-with-lease` & `--push-option` | Yes | Smart pack lease + hook options; dumb lease via CAS-under-LOCK | **Verified** |
| Shallow (`--depth`) & partial clone (`--filter`) | Yes | `--depth`, `blob:none`, `tree:0`, `tree:<n>`, `blob:limit=<n>`, `object:type=…`, `combine:`, `sparse:oid=` | **Verified** |
| Self-hosted forge (`arks serve`) | Not built in | Single-process HTTP + SSH + TLS + REST API + embedded SSR Web UI (multi-repo, RBAC, 2FA, webhooks, private repos, archived guards, session revocation) | **Verified** |
| Forge CLI client (`arks pr`, `issue`, `auth`, `release`, `actions`) | External `gh` | All 171 v1 commands verified in Docker; GitHub-platform-only groups (`codespace`, `copilot`, `extension`) fail closed with exit 2 | **Verified** (v1 scope) |
| OAuth / credential helpers | Via helpers | OAuth Device Flow + external `credential.helper` / askpass / TTY / OS wallets | **Verified** |

## Signing and credentials

| Area | Stock Git | arks | Status |
|------|-----------|------|--------|
| SSH commit signing & verification (`gpg.format=ssh`) | Yes | Yes (`arks commit -S`, `arks verify-commit`) | **Verified** |
| OpenPGP & X.509 commit signing | Yes | Yes (`gpg.format=openpgp` / `x509`) | **Verified** |
| Signed tags (`tag -s`, `verify-tag`) | Yes | Yes | **Verified** |
| Credential helper, askpass, TTY, OS wallets | Yes | Supported first-party subset | **Verified** |

## Performance and concurrency

| Area | Stock Git | arks | Status |
|------|-----------|------|--------|
| Clean-room 19-journey suite (≤0.8× median wall-clock) | Oracle (2.39.5) | **19/19** journeys meet ≤0.8× target | **Verified** |
| Aggressive ≤0.5× median wall-clock | Oracle (2.39.5) | **19/19** in sole Docker hardlink run ([receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111032000-eng-hard-alias-hardlink-g19)); archival partial/8-of-8 receipts retained | **Verified** (sole run) |
| Large-scale 24-workload benchmark (`v1.3.0`, 10k monorepo & 1k packed history) | Oracle (2.43.0) | **22/24** `≤ 1.00×` (`0/24 > 1.20×`, **`0.697×`** geomean, `0.98×` pack size, `21.9 MiB` RSS) | **Verified** |
| Multi-session leases, batch-apply, worktree/ref-shard, shared-index N-way | N/A | Clean-room verified concurrency modes on standard `.git` (**100/100** commits under 100-agent storm) | **Verified** |
| **Arks Kinetic (opt-in):** stable `ChangeUid`, non-blocking conflicts, full `K-Journal` undo, `arks sl`/`absorb`/Revsets | N/A | Dual-plane `.git/arks/kinetic/` keeps `.git` 100% `git fsck --full --strict` pure across 1,000 interleaved ops; 64-process MVCC `0` lost ops ([Arks Kinetic](../kinetic/)) | **Verified** (`v2.0`) |
| **Arks Kinetic scale & swarms:** `arks ws` (Tier 1A/1B), `push --onto`, Stacked PRs, Zero-Node `arks ui`, `arks sandbox`/`swarm`, Headless API | N/A | **100/100** workspaces on 50k files, **100k** graph, **32/32** `push --onto`, `0` UI DAST findings, **24/24** swarm, **`0/140`** CVEs; `/dev/fuse` host-gated. | **Verified** (`v2.0`) |
| Live third-party forge latency SLO | N/A | Secrets-gated operator harness ready; unmeasured without secrets (honest SKIP) | **Owner policy** |

## Explicit non-goals and boundaries

- **Object store stays `.git`:** CELIR was not adopted and is withdrawn from the Cargo workspace. Arks Kinetic isolates sidecar metadata under `.git/arks/kinetic/` while keeping `.git/objects` 100% stock Git.
- **No cryptographic immunity claims:** SHA-1 collision detect-and-refuse is verified, but absolute cryptographic immunity for SHA-1 is mathematically impossible.
- **No desktop Tk GUI embeds:** `gitk`, `git-gui`, and `citool` remain external tools (`arks ui` is a separate zero-Node browser UI).
- **Opt-in kernel VFS mount (`--features vfs`):** `VirtualTreeFs` projection and FUSE v7 framing are clean-room verified; live kernel `/dev/fuse` mounting is host-gated and excluded from default static musl builds.
- **No GitHub-proprietary platform extensions:** `codespace`, `copilot`, `extension`, and similar GitHub-only groups exit 2 rather than stubbing behavior.
- **No invented live-forge latency numbers:** Live third-party forge scale benchmarks require operator secrets and real receipts (see [Forge scale harness](../forge-scale/)).
- **Release timing is owner-controlled:** Public binary tags (`v*`) and OIDC registry pushes require explicit maintainer approval (see [Release channels](../release/)).

## Next

[Arks Kinetic](../kinetic/) [From Git / jj / Sapling](../migrating-from-jj-sapling/) [Completeness](../completion/) [Limits](../limits/)
