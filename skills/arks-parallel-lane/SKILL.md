---
name: arks-parallel-lane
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
(Note: `arks hub pr list` is an equivalent alias.)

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

On `arks` 2.x, use dedicated worktrees/workspaces (`arks worktree add` or `arks workspace`) per agent session so concurrent sessions never contend on a single working tree or `.git/index`.
