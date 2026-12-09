---
name: kinetic-workspaces
description: "Isolate concurrent multi-agent sessions with single-path virtual lanes (arks lane), Tier 1A in-memory workspaces, Tier 1B copy-on-write sparse profiles with opt-in --share-cache, unified arks worktree/ws K-Journal registration, and unified resource/intent leases (arks lease --lane). Use when multiple agents or parallel compilers operate on one shared .git repository in arks v2.x."
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v2"
---

# Multi-Agent Workspaces, Virtual Lanes & Unified Leases (`K-Scale`, `arks v2.x`)

Give every concurrent AI agent or parallel build session the right isolation level backed by **one shared `.git/objects/` store** instead of cloning N copies of a repository.

## 1. Choose Between Single-Path `arks lane` vs. Physical Isolation

| Tier / Mode | Command Pattern | Best For |
|---|---|---|
| **Single-Path Virtual Lane** | `arks lane create <name>` + `ARKS_LANE=<name>` | Disjoint file/hunk tasks in one checkout with zero duplicate disk or build tree |
| **Tier 1A (`--in-memory`)** | `arks workspace spawn <id> --in-memory --from main` | AI edits, speculative diffs, CI bots needing zero disk checkouts |
| **Tier 1B (`--cow --profile`)** | `arks ws spawn <id> --cow --profile <name> [--dir <path>] [--share-cache]` | Parallel compilers or test runners (`cargo`, `npm`) needing isolated files; registers a stock Git linked worktree (`colocated: true`); `--share-cache` opts into shared build caches |
| **Unified Linked Worktree** | `arks worktree add <path> <branch>` / `arks ws spawn --colocate` | Full OS checkout shared with external tools, auto-registered in `K-Journal` when Kinetic is enabled |

Note: `arks workspace <cmd>`, `arks ws <cmd>`, and `arks kinetic workspace <cmd>` are identical aliases. `--cow` and `--physical` always register a stock-Git linked worktree (`git worktree list`) alongside `--colocate`; configure repository-local placement with `arks config workspace.root .claude/worktrees` or `[workspace] root` in `.arks/policy.toml` (nested `--dir` paths inside the main worktree are allowed when git-ignored and free of tracked files). Inspect all active lanes, linked worktrees, and workspaces together via `arks sl --json` or `arks ui`.

## 2. Unified `worktree` / `ws` Registration & Opt-In `--share-cache`

- **Unified `worktree` <-> `ws --colocate` behavior:**
  - **When Kinetic mode is enabled:** `arks worktree add <path> [<commit-ish>]` registers both `.git/worktrees/<id>` and a `WorkspaceRecord` (`.git/arks/kinetic/workspaces/<id>.json`, `WorkspaceTier::Physical`) + `K-Journal` `RepoView.workspaces` entry matching `arks ws spawn --colocate`. `arks worktree remove` and `arks worktree prune` unregister both atomically inside a `K-Journal` operation.
  - **When Kinetic mode is disabled:** `arks worktree add|remove|prune` remains a pure Git-compat no-op for `.git/arks/kinetic/` (writes zero Kinetic sidecars).
- **Opt-in CoW shared build cache (`--share-cache`):**
  - Build/package caches stay isolated by default so parallel workspaces do not contend on lockfiles or artifacts unless you opt in explicitly.
  - Pass `--share-cache` (or `--share-cache=<relpath,...>` to name explicit paths instead of standard caches like `target`, `.cargo`, or `node_modules`) to link workspace caches safely to a repository-scoped cache root under strict path-containment validation:

```sh
# Tier 1B CoW workspace with opt-in shared build cache:
arks ws spawn agent-02 --cow --profile core --share-cache
arks workspace scan agent-02 --json
arks workspace list --json
```

## 3. In-Memory & Sparse CoW Lifecycle

```sh
# Zero-disk Tier 1A workspace lifecycle:
arks workspace spawn agent-01 --in-memory --from main
arks workspace exec agent-01 --read Cargo.toml
arks workspace exec agent-01 --write src/lib.rs --content "pub fn ok() -> bool { true }\n"
arks workspace exec agent-01 --diff
arks workspace exec agent-01 --commit -m "feat: update lib" --json

# Tear down cleanly (add --keep-files to unregister while retaining disk files):
arks workspace remove agent-01 --json
arks ws rm agent-02
```

Define reusable sparse slices under `.arks/profiles/<name>.toml`:

```toml
name = "core"
include = ["Cargo.toml", "Cargo.lock", "crates/arks-core/**"]
exclude = ["target/**"]
```

## 4. Coordinate Concurrent Writers with Unified Leases (`arks lease`)

Acquire scoped resource, symbol, or `ChangeUid` intent leases — optionally bound to a virtual lane via `--lane <name>` — before parallel sessions touch overlapping paths:

```sh
arks lease acquire --path crates/arks-core --lane feat-core --holder agent-01 --ttl 300 --intent "refactor parser" --json
arks lease check --holder agent-01 --path crates/arks-core --json
arks lease list --json
arks lease release --holder agent-01 --path crates/arks-core --json
```

Rules:
- Claim disjoint directory, hunk, or sparse-profile scopes before spawning parallel edits.
- In concurrent shared-checkout virtual-lane workflows (`arks lane`), a lane-bound lease (`arks lease acquire --path <prefix> --lane <name>`) or explicit `arks lane assign` is **required for correctness** (without a lease, ambient `ARKS_LANE` attributes unleased edits to whichever lane runs first). Enable `[kinetic] require_lease = true` in `.arks/policy.toml` (`arks config arks.lane.requireLease true`) to block unleased auto-claims.
- Committed virtual lanes pin `refs/arks/lanes/<name>` for GC reachability while keeping `.git/index` synchronized with `HEAD`.
- Passing `--lane <name>` binds matching uncommitted edits automatically to `<name>` and enforces conflict checks against sibling lanes/holders.
- Never force-release another active session's unexpired lease unless recovering a verified stale/crashed actor.
- Treat `arks lease` collisions as a signal to sequence work or integrate via `arks swarm integrate --linear` / `arks conflict inspect`.
