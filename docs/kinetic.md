---
title: Kinetic Mode
description: Opt-in dual-plane Git-pure workflow in arks v2.0 with stable Change IDs, non-blocking algebraic conflicts, lock-free undo, Smartlog, Revsets, and multi-agent primitives
nav_order: 51
sections:
  - {c: features, name: pillars, cols: 3}
  - quickstart
  - dual-plane
  - kflow
  - safety
  - revsets
  - verification
  - benchmarks
  - {c: cta, name: next}
---

# Kinetic Mode (`arks v2.0`)

**Kinetic Mode** adds stacked-commit ergonomics, non-blocking conflicts, full operation-log undo, sub-millisecond multi-agent workspaces, atomic server-side `push --onto`, and an embedded Zero-Node Graph UI to `arks` — while keeping your repository **100% standard `.git` on disk** (`git fsck --full --strict` clean with zero proprietary tree artifacts).

- **Classic Git / `gh` drop-in stays untouched:** Invoking `arks` through `alias git=arks`, `alias gh=arks`, or `arks shim install` keeps strict `git` and `gh` personality semantics with **0 regressions** across all 185 verified CLI commands.
- **Opt-in by default:** `arks init` stays classic Git-compatible; opt in per repository via `arks init --kinetic` or `arks kinetic enable`. Multi-agent commands (`arks ws spawn`, `arks sandbox fork`) enable Kinetic Mode automatically.

## At a glance

- **Zero `.git` pollution** — Conflicted revisions project into valid standard Git trees while algebraic conflict manifests stay isolated under `.git/arks/v2/`. Stock `git`, IDEs, and GitHub/GitLab always see a pure Git repository. `status:available`
- **Non-blocking stacks & instant undo** — Stable 128-bit `ChangeUid` identifiers (`k-...`) survive `amend`, `absorb`, `split`, `fold`, and auto-restack. Every mutation records into a lock-free MVCC operation journal (`K-Journal`) with `arks undo --preview` and `--at-op <id>`. `status:available`
- **Agent-native scale & Zero-Node UI** — Spawn 100 isolated in-memory or CoW workspaces (`arks ws`), land 32 concurrent agents with `arks push --onto main` (`0` race rejects), inspect stacks in embedded `arks ui`, and fan-in 24-agent attested swarms (`arks sandbox` + `arks swarm integrate`). `status:available`

## 30-second quickstart

Enable Kinetic Mode on a new or existing Git repository without changing `.git/objects` or breaking `git status`:

```bash
# New repository or existing Git clone:
arks init --kinetic
# Or enable in place on an existing repo:
arks kinetic enable
arks kinetic status

# Daily stacked-commit loop:
arks sl                                # Compact Smartlog of draft stacks
arks draft -m "wip: add parser"        # Start a new tracked draft revision
arks amend --to <change-uid>           # Amend an earlier commit and auto-restack descendants
arks absorb --dry-run                  # Preview automatic hunk routing across your stack
arks absorb                            # Route working-copy hunks into owning commits
arks undo --preview                    # Inspect exact ref and head restoration before undoing
arks undo                              # Atomically roll back the previous operation
```

## Dual-plane `.git` architecture

![arks v2.0 Dual-Plane .git Storage Architecture](../assets/diagrams/dual-plane-storage.svg)

Kinetic Mode splits repository state into two strictly separated planes so external Git tools never encounter non-standard tree entries:

| Plane | On-disk path | Responsibility | Interop guarantee |
|-------|--------------|----------------|-------------------|
| **Standard Git plane** | `.git/objects/`, `.git/refs/`, `.git/HEAD`, `.git/index` | Pure commits, trees, blobs, packs, and refs | 100% readable/writable by stock `git`, IDEs, and third-party remotes (`git fsck --full --strict` clean) |
| **Kinetic sidecar plane** | `.git/arks/v2/` (`kmeta`, `conflicts`, `journal`, `attestations`) | `ChangeUid` lineage, algebraic conflict manifests, lock-free MVCC `K-Journal`, SHA-256 verification attestations | Content-addressed atomic files ignored by stock Git; zero `.jjconflict-*` tree leaks |

- **Portable identity across hosts:** Optional standard Git commit trailers (`Arks-Change-Id: <crockford-base32>`) preserve revision identity when pushing to GitHub, GitLab, or any plain Git server.
- **External `git` reconciliation:** If an IDE, hook, or teammate runs stock `git commit` or `git rebase` directly in the repository, Kinetic Mode detects and imports the external mutations cleanly on the next operation.

## Everyday `K-Flow` commands (Two-Tier Hybrid CLI)

Every Kinetic v2.0 command is reachable both through the canonical **`arks kinetic <subcmd>`** umbrella (`arks kinetic --help` prints the complete v2.0 map) and as a first-class flat shortcut strictly under the native **`arks`** personality (`git` and `gh` personalities stay 100% isolated; run `arks help --json` for machine-readable agent discovery — see [CLI personality](../cli-personality/)):

| Goal | Command (flat shortcut or `arks kinetic <cmd>`) | Notes |
|------|------------------------------------------------|-------|
| Inspect active stacks | `arks sl`, `arks sl --all`, `arks sl --live` | Read-only safe on classic repos; add `--live` for PR/CI badges; `-r <revset>` to filter |
| Create & navigate drafts | `arks draft -m "..."`, `arks next`, `arks prev` | Optional `--intent`, `--task`, `--agent` provenance headers; full `--json` support |
| Amend & route hunks | `arks amend [--to <rev>]`, `arks absorb [-n]` | Automatically restacks descendant commits while preserving `ChangeUid`; full `--json` support |
| Split & fold history | `arks split --paths <p1,p2> -m "..."`, `arks fold --from <a> --into <b>` | Non-interactive, script-friendly history shaping with `--json` |
| Multi-parent megamerge | `arks kinetic compose <rev1> <rev2> [-m "..."]` | Composes parallel streams non-modally via algebraic `K-Merge` (flat alias `arks compose` preserved) |
| Resolve divergent changes | `arks kinetic converge [<change-uid>]` | Algebraically merges divergent rewrites sharing one `ChangeUid` (flat alias `arks converge` preserved) |
| Inspect non-blocking conflicts | `arks conflict list [--json]`, `arks conflict inspect [<rev>] [--json]` | Read-only safe on classic repos; edit conflicted files and run `arks amend` to resolve and propagate |
| Full undo & time-travel | `arks undo [--preview\|-i]`, `arks redo`, `arks op log\|restore\|revert` | Full `--json` support; query safely with `--at-op <op-id>`; compact with `arks kinetic gc-journal --retain <n>` |
| Parallel workspaces & swarms | `arks workspace` (alias `ws`), `arks sandbox`, `arks swarm integrate` | Isolated Tier 1A/1B workspaces, attested sandboxes, and atomic multi-agent fan-in |

## Guarded auto-snapshot safety gates

Working-copy snapshotting in Kinetic Mode enforces three built-in safety boundaries before touching `.git/objects/`:

1. **Size fence:** Oversized binaries above the configured byte limit are skipped automatically with a warning (`arks lfs track <path>` or `.gitignore`) instead of bloating the object store.
2. **Secret quarantine:** High-entropy secret patterns (cloud credentials, API tokens, private key headers) are flagged and blocked before entering `.git/objects/`.
3. **`.git/HEAD` stabilization:** External tools (`cargo`, `rustc`, IDE Git plugins, `git status`, `git diff`) always observe a valid `.git/HEAD` and index — never a broken detached state mid-edit.

Read-only queries (`arks sl`, `arks revset`, `arks conflict list|inspect`, `arks op log`, `arks doctor`) never mutate a classic repository or create `.git/arks/v2/` before you explicitly opt in.

## Revset queries & unified leases (`arks lease`)

Query commit graphs and working sets concisely with the pure-Rust `arks-revset` evaluator:

```bash
arks revset 'mutable() & ~conflicts()'
arks revset 'ancestors(main) & author("alice")'
arks revset 'agent("*") & verified()'
arks revset 'mutable()' --json
```

Coordinate parallel sessions declaratively with **`arks lease`** (unified durable resource leases + v2 path/`ChangeUid` scoped intent leases; also reachable via `arks kinetic lease`):

```bash
arks lease acquire --path crates/arks-core --holder agent-01 --ttl 300 --intent "refactor parser" --json
arks lease list --json
arks lease check --holder agent-01 --path crates/arks-core --json
arks lease release --holder agent-01 --path crates/arks-core --json
```

## Clean-room verification summary

All Kinetic Mode pillars are verified inside Docker clean-room (`git version 2.39.5`) alongside full `v1.x` non-regression and `0/140` OSV.dev supply-chain CVE checks:

| Verified area | Clean-room result | Receipt |
|---------------|-------------------|---------|
| **Clean-room IP & supply chain** | `0` license/IP violations (`Apache-2.0 OR MIT`), `0` `gix`/CELIR/stock-tool spawns, `0/140` OSV CVEs | [IP & license receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129161000-v200-g40-cleanroom-ip/receipt.json) · [integrated prerelease receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) |
| **Dual-plane `git fsck` purity** | 1,000 randomized interleaved Kinetic + stock `git` mutations (incl. conflicts), `0` `git fsck` errors, `0` tree leaks | [dual-plane integrity receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162000-v200-g41-dual-plane-fsck/receipt.json) |
| **Algebraic `K-Merge` & 64-proc `K-Journal`** | 256-seed cancellation & 4-commit stack propagation PASS; 64-OS-process concurrent write storm, `0` lost ops, `0` `.tmp` residue | [algebraic MVCC receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162500-v200-g42-algebraic-mvcc-stress/receipt.json) |
| **`K-Flow` UX, Revsets & personality isolation** | Secret quarantine `0` bypasses, `v1.x` CLI exhaustive oracle `0` regressions, strict `git`/`gh` personality isolation | [UX & personality receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164000-v200-g43-kinetic-ux-and-personality/receipt.json) |
| **Two-Tier Hybrid CLI & adaptive factory** | `65/65` help cases (`0` bogus manpage fallbacks), `arks help --json` (`127` commands), unified `arks lease`, read-only opt-in safety (`0` sidecar writes), `0` leaked internal tokens, `K1–K6` `6/6` PASS | [CLI UX & factory receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130034205-v200-cli-ux-governance/receipt.json) · [report](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130034205-v200-cli-ux-governance/report.md) |

Dive deeper into each Kinetic subsystem:
- [Workspaces & monorepo scale](../kinetic-workspaces/) — 100-agent `arks ws`, 100k-commit `K-DAG`, `dirstate-v2`, optional `--features vfs`
- [Stacks, `push --onto` & Kinetic UI](../kinetic-forge-ui/) — 32-agent zero-reject `push --onto`, Commit Fabric, Stacked PRs, embedded Zero-Node `arks ui`
- [Agent swarms & headless API](../kinetic-swarm/) — 24-agent `arks sandbox`, SHA-256 attestations, `arks swarm integrate`, zero-checkout cloud API

## Measured reliability, stability & performance

The compiled `v2.0` release binary has been measured inside resource-capped Docker containers (`--cpus=2`, `--memory=768m`, `--nofile=1024:1024`, stock Git **2.43.0** oracle, `git fsck --full --strict` verified after every suite):

| Dimension | Measured Docker cgroup result | Integrity & resource footprint |
|---|---|---|
| **Kinetic stack & undo latency** | `arks sl` p50 **`5.76ms`**, `arks revset` p50 **`4.64ms`**, `arks undo` p50 **`17.53ms`**, `arks redo` p50 **`17.72ms`**, `arks amend` p50 **`48.81ms`**, `arks draft` p50 **`54.12ms`**, `arks absorb` p50 **`77.24ms`** | `git fsck` clean, `0` dummy conflict entries |
| **Non-blocking conflict handling** | Conflicted swarm integrate **`37.71ms`** with structured delegation ticket; single-command `arks undo` **`16.15ms`** | `git fsck` clean during conflict and after rollback |
| **100-agent in-memory workspaces** | **`45.37 spawns/s`** (`p50 = 21.37ms`, `p95 = 25.61ms`) + 100 concurrent isolated writes | **`0`** cross-contamination, **`0`** `.tmp` residue |
| **32-agent concurrent `push --onto`** | **`32 / 32`** first-attempt success (**`0` rejections**), **`19.16 commits/s`**, p50 `740.13ms` | Server peak RSS **`17.0 MiB`**, **`fd_delta = 0`**, `git fsck` clean |
| **Embedded Kinetic UI Keep-Alive soak** | 256 Keep-Alive requests across `/graph`, `/stacks`, `/agents/topology` & JSON API: p50 **`0.51ms`**, p95 **`1.23ms`**, p99 **`1.84ms`** | **`256/256`** HTTP 200, **`96/96`** strict CSP verified, **`fd_delta = 0`** |
| **24-agent autonomous swarm (12+12)** | 12 local attested sandboxes (`swarm integrate` **`30.76ms`**) + 12 concurrent zero-checkout cloud agents (**`12/12`** HTTP 201) converged in **`1.28s`** | **`24/24`** files landed, **`0`** rejections, **`fd_delta = 0`**, `git fsck` clean |
| **24-workload scale suite vs Git 2.43.0** | **`21 / 24`** workloads `<= 1.00×` Git (**`16/16`** on 10,002-file monorepo: `add` `0.36×`, `commit` `0.22×`, `repack` `0.31×`, `checkout` `0.48×–0.63×`, `clone` `0.60×`), **`0`** above `1.20×`, geometric mean **`0.73×`** | 1,000-commit pack ratio **`0.98×`** (`637 KB` vs `653 KB`), peak RSS **`22.1 MiB`** |
| **Overload, chaos & 5-minute soak** | 100/100 coordinated commits (`71.13 commits/s`); `48/48` Slowloris evicted (`408`), `16/16` bombs blocked, `180/180` concurrent Forge writes (`0` lost); `SIGKILL ×3` (`71/71` persisted, `0` orphan `.tmp`), `ENOSPC`, `RLIMIT_NOFILE=128`, `SIGHUP ×10`; 300s soak (**46,669** HTTP 200, **1,304** Forge writes, **196** pushes, **196** LFS, **142** SSH) | **`0` open findings**, soak p95 `2.00ms` → **`1.58ms`**, peak RSS **`16.4 MiB`**, **`fd_delta = 0`** |

Receipts: [Kinetic benchmark report](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130022149-v2-0-kinetic-bench/report.md) · [24-workload scale report](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130021459-v2-0-scale-bench/report.md) · [Overload, chaos & 5-minute soak report](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130022115-v2-0-stress-s1-s6-zero-findings/report.md) · [`findings.json`](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130022115-v2-0-stress-s1-s6-zero-findings/findings.json).

Reproduce locally inside Docker:

```bash
bash verify/bench/run-kinetic-bench-docker.sh --arks-bin target/release/arks
bash verify/bench/run-scale-docker.sh --arks-bin target/release/arks --repeats 3 --assert-targets
bash verify/stress/run-stress-docker.sh --profile overload --scenarios s1,s2,s3,s4,s5,s6 --soak-minutes 5 --arks-bin target/release/arks
```

## Next

[Workspaces & monorepo scale](../kinetic-workspaces/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [Agent swarms & headless API](../kinetic-swarm/) [From Git / jj / Sapling](../migrating-from-jj-sapling/) [Completeness](../completion/)
