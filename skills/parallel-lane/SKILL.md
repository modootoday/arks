---
name: parallel-lane
description: "Coordinate concurrent AI agent or multi-session development with arks by claiming disjoint file scopes, avoiding hot-file collisions, and converting colliding parallel branches into stacked PRs. Use when multiple agents or developers work on the same repository concurrently."
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v1,v2"
---

# Parallel Lane & Hot-File Guard with `arks`

When multiple coding agents or sessions work on the same repository in parallel, unmanaged `main`-based branches collide on shared files (`Cargo.toml`, `package.json`, lockfiles, routers, registries). Follow this protocol before editing or opening a PR.

## 1. Inspect Active Peers Before Branching

```sh
arks fetch origin
arks pr list --state open
```

Note: `arks hub pr ...` is an equivalent alias for `arks pr ...`.

Check which files and subsystems active open PRs already touch:
- **Disjoint files:** Safe to open a parallel branch off `origin/main`.
- **Overlapping files or shared hot files** (`Cargo.toml`, `Cargo.lock`, `package.json`, `package-lock.json`, `wrangler.toml`, route tables, generated registries): **Do NOT open a competing parallel branch off `main`.**

## 2. Choose Between Disjoint Parallel Lane vs. Stacked PR

| Situation | Required Action |
|---|---|
| Zero file overlap with open PRs | Create a task-scoped branch off `origin/main` (e.g., `feat/<lane>/<slug>`). |
| Touches a file already modified by open PR `#N` | **Stack on top of `#N`'s head branch** (`arks checkout -b <branch> origin/<peer-head>`) and add `Depends on #N` to your PR body. |
| Touches a shared lockfile/manifest only | Defer manifest edits to a single integrator PR or stack directly on the active manifest PR. |

## 3. Keep Working Trees Isolated

- Never commit unrelated dirty files owned by another session; stage only your task's paths explicitly (`arks add <path>`).
- Keep each PR small and single-purpose so rebasing takes seconds.
- Re-check `arks status` and `arks diff --stat origin/main` before pushing to verify no accidental hot-file drift crept into your diff.

## 4. Optional `arks v2.x` Multi-Session Workspace Isolation

On `arks` 2.x:
- Isolate each agent session via `arks worktree add` or Kinetic workspaces (`arks workspace spawn <id> --in-memory --from main` or `arks ws spawn <id> --cow --profile <name>`), sharing one `.git/objects/` store with zero cross-contamination.
- Coordinate shared paths and `ChangeUid` intent explicitly with unified leases (`arks lease acquire --path <dir> --holder <id> --ttl 300 --intent "..." --json`, `arks lease check`, `arks lease release`).
- Land disjoint edits onto live trunk without client-side retry loops via `arks push origin --onto main`.
