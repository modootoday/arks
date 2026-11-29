---
title: Kinetic Mode (v2.0)
description: Dual-plane Git-pure workflow with stable Change IDs, non-blocking conflicts, full undo, Smartlog, multi-agent workspaces, atomic push --onto, Stacked PRs, and embedded Kinetic Graph UI
nav_order: 16
---

# Kinetic Mode (`arks v2.0`)

**Kinetic Mode** extends `arks` with modern stacked-commit, undoable operation-log, and multi-agent swarm capabilities while keeping `.git` **100% stock-Git compatible** (`git fsck --full --strict` clean with zero dummy conflict trees).

- Running `arks` as `git` (`alias git=arks` or `arks shim install`) or `gh` preserves 100% classic behavior unchanged.
- Classic `arks init` stays Git-compatible by default; opt in with `arks init --kinetic` or `arks kinetic enable` (multi-agent commands `arks ws spawn` and `arks sandbox fork` enable Kinetic Mode automatically).

## 1. Dual-Plane `.git` Storage & Stable Change IDs

All Kinetic metadata is stored under `.git/arks/v2/` using atomic, content-addressed files ignored by stock Git:

- **Stable `ChangeUid`:** Every revision carries a 128-bit Crockford Base32 identifier (`k-...`) that survives `amend`, `absorb`, `split`, `fold`, `rebase`, and `restack`. Optional standard Git commit trailers (`Arks-Change-Id: ...`) preserve identity across third-party Git hosts.
- **Non-blocking Conflicts:** Rebases, merges, and swarm integrations never halt midway. Overlapping edits are captured as algebraic conflict manifests under `.git/arks/v2/conflicts/`, projected cleanly into standard Git trees, and resolved later via `arks conflict list` / `arks conflict resolve`.
- **Operation Journal (`K-Journal`) & Instant Undo:** Every mutation appends an immutable operation record with lock-free multi-head convergence. Inspect history with `arks op log`, preview with `arks undo --preview`, roll back any operation or entire swarm wave with `arks undo`, or query historical state with `--at-op <id>`.

```bash
arks init --kinetic
arks sl                      # Smartlog of your active draft stacks
arks draft -m "wip: parser"  # Create a draft revision on top of @
arks amend --to <change-id>  # Amend an earlier commit and auto-restack descendants
arks absorb                  # Route working-copy hunks into owning commits in the stack
arks undo --preview          # Preview exact ref/head changes before undoing
arks undo                    # Atomically restore previous repository state
```

## 2. Guarded Auto-Snapshot Safety Gates

In Kinetic Mode, working-copy edits are snapshotted safely while protecting against accidental leaks:

- **Size Fence:** Oversized binaries above the configured byte limit are skipped automatically with a warning instead of bloating `.git/objects/`.
- **Secret Quarantine:** Files matching high-entropy secret patterns (cloud keys, tokens, private key headers) are flagged or blocked before entering the object store.
- **`.git/HEAD` Stabilization:** External tools (IDEs, `git status`, `git diff`) continue seeing a valid `.git/HEAD` and index at all times.

## 3. Revset Queries & Scoped Intent Leases

Query revisions concisely using `arks revset` (or `-r`):

```bash
arks revset 'draft() & ~conflicts()'
arks revset 'ancestors(main) & author("alice")'
arks revset 'agent("*") & verified()'
```

Coordinate parallel sessions declaratively with path-prefix and change-scoped leases (`arks lease`).

## 4. Multi-Agent Workspaces & Monorepo Scale (`arks ws`)

Spawn isolated parallel workspaces sharing one `.git` object store:

```bash
# Sub-millisecond Tier 1A in-memory workspace (zero disk checkout)
arks ws spawn agent-01 --in-memory

# Tier 1B copy-on-write workspace with sparse profile (`.arks/profiles/*.toml`)
arks ws spawn agent-02 --cow --profile core

# List and clean up workspaces
arks ws list
arks ws rm agent-01
```

Optional OS-API virtual filesystem projection is available via `--features vfs` while keeping minimal static musl builds free of kernel VFS dependencies.

## 5. Commit Fabric, Server-Side Atomic `push --onto` & Stacked PRs

Eliminate push-race retry loops and review stacks seamlessly:

```bash
# Server-side atomic push-rebase onto live trunk (in-memory merge on arks serve)
arks push origin --onto main

# Mirror draft work to private server namespace and recover across machines
arks fabric sync
arks fabric recover <change-uid>

# Submit or synchronize a stack of commits (arks serve, GitHub, or GitLab)
arks stack submit --trunk main
arks stack sync

# Smartlog enriched with live PR & CI badges
arks sl --live
```

## 6. Embedded Interactive Kinetic Graph UI (`arks ui`)

Launch a local, single-binary interactive graph and topology viewer with strict Content Security Policy (`default-src 'self'`, zero Node.js or external CDNs):

```bash
arks ui
```

Hosted repositories on `arks serve` expose the same views at `/graph`, `/stacks`, and `/agents/topology`, supporting drag-and-drop non-blocking rebase, `ChangeUid` evolution inter-diffs, visual `undo` scrubbing, and live multi-agent topology inspection.

## 7. Speculative Sandboxes, Attestations, Swarm Fan-In & Headless API

Run autonomous multi-agent workflows natively on top of Git:

```bash
# Fork N isolated in-memory sandboxes, edit, commit, and verify with SHA-256-chained attestations
arks sandbox fork --count 4 --prefix bot --in-memory
arks sandbox write bot-00 src/feature.rs --content "// verified code\n"
arks sandbox commit bot-00 -m "feat: add shard 0" --intent "implement shard 0" --task TASK-101
arks sandbox eval bot-00 --policy unit-v1 -- cargo test --quiet

# Atomically fold N agent revisions into one converged commit atop main (rollbackable via `arks undo`)
arks swarm integrate bot-00,bot-01,bot-02,bot-03 --onto main --json
```

Stateless cloud agents with zero local checkout can inspect trees/blobs, stage patches, run merge checks, create attested commits with `auto_rebase: true`, and submit stacks over HTTPS via `/api/v1/repos/{owner}/{repo}/kinetic/{tree,blob,patch,merge-check,commit,attest,stack}` using standard RBAC Bearer tokens.
