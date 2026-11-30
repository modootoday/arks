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

## Everyday `K-Flow` commands

All 22 Kinetic verbs live strictly under the native `arks` personality (see [CLI personality](../cli-personality/)):

| Goal | Command | Notes |
|------|---------|-------|
| Inspect active stacks | `arks sl`, `arks sl --all`, `arks sl --live` | Add `--live` for PR, review, and CI badges; `-r <revset>` to filter |
| Create & navigate drafts | `arks draft -m "..."`, `arks next`, `arks prev` | Optional `--intent`, `--task`, `--agent` provenance headers |
| Amend & route hunks | `arks amend [--to <rev>]`, `arks absorb [-n]` | Automatically restacks descendant commits while preserving `ChangeUid` |
| Split & fold history | `arks split --paths <p1,p2> -m "..."`, `arks fold --from <a> --into <b>` | Non-interactive, script-friendly history shaping |
| Multi-parent megamerge | `arks compose <rev1> <rev2> [-m "..."]` | Composes parallel streams non-modally via algebraic `K-Merge` |
| Resolve divergent changes | `arks converge [<change-uid>]` | Algebraically merges divergent rewrites sharing one `ChangeUid` |
| Inspect non-blocking conflicts | `arks conflict list [--json]`, `arks conflict inspect [<rev>] [--json]` | Edit conflicted files and run `arks amend` to resolve and propagate across descendants |
| Full undo & time-travel | `arks undo [--preview\|-i]`, `arks redo`, `arks op log\|restore\|revert` | Query historical states safely with `--at-op <op-id>`; compact with `arks kinetic gc-journal --retain <n>` |

## Guarded auto-snapshot safety gates

Working-copy snapshotting in Kinetic Mode enforces three built-in safety boundaries before touching `.git/objects/`:

1. **Size fence:** Oversized binaries above the configured byte limit are skipped automatically with a warning instead of bloating the object store.
2. **Secret quarantine:** High-entropy secret patterns (cloud credentials, API tokens, private key headers) are flagged and blocked before entering `.git/objects/`.
3. **`.git/HEAD` stabilization:** External tools (`cargo`, `rustc`, IDE Git plugins, `git status`, `git diff`) always observe a valid `.git/HEAD` and index — never a broken detached state mid-edit.

## Revset queries & scoped intent leases

Query commit graphs and working sets concisely with the pure-Rust `arks-revset` evaluator:

```bash
arks revset 'draft() & ~conflicts()'
arks revset 'ancestors(main) & author("alice")'
arks revset 'agent("*") & verified()'
arks revset 'draft()' --json
```

Coordinate parallel sessions declaratively with path-prefix and `ChangeUid`-scoped intent leases bound to `K-Journal` epochs:

```bash
arks kinetic lease acquire --path crates/arks-core --holder agent-01 --ttl 300 --intent "refactor parser"
arks kinetic lease list --json
arks kinetic lease check --holder agent-01 --path crates/arks-core
arks kinetic lease release --holder agent-01 --path crates/arks-core
```

## Clean-room verification summary

All Kinetic Mode pillars are verified inside Docker clean-room (`git version 2.39.5`) alongside full `v1.x` non-regression and `0/140` OSV.dev supply-chain CVE checks:

| Verified area | Clean-room result | Receipt |
|---------------|-------------------|---------|
| **Clean-room IP & supply chain** | `0` license/IP violations (`Apache-2.0 OR MIT`), `0` `gix`/CELIR/stock-tool spawns, `0/140` OSV CVEs | [IP & license receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129161000-v200-g40-cleanroom-ip/receipt.json) · [integrated prerelease receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) |
| **Dual-plane `git fsck` purity** | 1,000 randomized interleaved Kinetic + stock `git` mutations (incl. conflicts), `0` `git fsck` errors, `0` tree leaks | [dual-plane integrity receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162000-v200-g41-dual-plane-fsck/receipt.json) |
| **Algebraic `K-Merge` & 64-proc `K-Journal`** | 256-seed cancellation & 4-commit stack propagation PASS; 64-OS-process concurrent write storm, `0` lost ops, `0` `.tmp` residue | [algebraic MVCC receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129162500-v200-g42-algebraic-mvcc-stress/receipt.json) |
| **`K-Flow` UX, Revsets & personality isolation** | Secret quarantine `0` bypasses, `v1.x` CLI exhaustive oracle `0` regressions, strict `git`/`gh` personality isolation | [UX & personality receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164000-v200-g43-kinetic-ux-and-personality/receipt.json) |

Dive deeper into each Kinetic subsystem:
- [Workspaces & monorepo scale](../kinetic-workspaces/) — 100-agent `arks ws`, 100k-commit `K-DAG`, `dirstate-v2`, optional `--features vfs`
- [Stacks, `push --onto` & Kinetic UI](../kinetic-forge-ui/) — 32-agent zero-reject `push --onto`, Commit Fabric, Stacked PRs, embedded Zero-Node `arks ui`
- [Agent swarms & headless API](../kinetic-swarm/) — 24-agent `arks sandbox`, SHA-256 attestations, `arks swarm integrate`, zero-checkout cloud API

## Next

[Workspaces & monorepo scale](../kinetic-workspaces/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [Agent swarms & headless API](../kinetic-swarm/) [From Git / jj / Sapling](../migrating-from-jj-sapling/) [Completeness](../completion/)
