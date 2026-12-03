---
name: arks-kinetic-workspaces
description: Isolate concurrent multi-agent sessions with Arks Kinetic Tier 1A in-memory workspaces, Tier 1B copy-on-write sparse profiles, K-DAG/dirstate-v2 scaling, and unified resource/intent leases (arks lease). Use when multiple agents or parallel compilers operate on one shared .git repository in arks v2.x.
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v2"
---

# Multi-Agent Workspaces & Unified Leases (`K-Scale`, `arks v2.x`)

Give every concurrent AI agent or parallel build session an isolated workspace backed by **one shared `.git/objects/` store** instead of cloning N copies of a repository.

## 1. Choose the Right Workspace Tier

| Tier | Command Pattern | Best For |
|---|---|---|
| **Tier 1A (`--in-memory`)** | `arks workspace spawn <id> --in-memory --from main` | AI edits, speculative diffs, CI bots needing zero disk checkouts |
| **Tier 1B (`--cow --profile`)** | `arks ws spawn <id> --cow --profile <name>` | Parallel compilers, test runners (`cargo`, `npm`) needing real files for a sparse slice |
| **Classic Worktree** | `arks worktree add <path> <branch>` | Traditional linked OS checkout shared with external Git tools |

Note: `arks workspace <cmd>`, `arks ws <cmd>`, and `arks kinetic workspace <cmd>` are identical aliases.

## 2. In-Memory & Sparse CoW Lifecycle

```sh
# Zero-disk Tier 1A workspace lifecycle:
arks workspace spawn agent-01 --in-memory --from main
arks workspace exec agent-01 --read Cargo.toml
arks workspace exec agent-01 --write src/lib.rs --content "pub fn ok() -> bool { true }\n"
arks workspace exec agent-01 --diff
arks workspace exec agent-01 --commit -m "feat: update lib" --json

# Tier 1B CoW workspace with reusable sparse profile (.arks/profiles/<name>.toml):
arks ws spawn agent-02 --cow --profile core
arks workspace scan agent-02 --json
arks workspace list --json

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

## 3. Coordinate Concurrent Writers with Unified Leases (`arks lease`)

Acquire scoped resource or Kinetic `ChangeUid` intent leases before parallel sessions touch overlapping paths:

```sh
arks lease acquire --path crates/arks-core --holder agent-01 --ttl 300 --intent "refactor parser" --json
arks lease check --holder agent-01 --path crates/arks-core --json
arks lease list --json
arks lease release --holder agent-01 --path crates/arks-core --json
```

Rules:
- Claim disjoint directory or sparse-profile scopes before spawning parallel edits.
- Never force-release another active session's unexpired lease unless recovering a verified stale/crashed actor.
- Treat `arks lease` collisions as a signal to sequence work or integrate via `arks swarm integrate` / `arks conflict inspect`.
