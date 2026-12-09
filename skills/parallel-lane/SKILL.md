---
name: parallel-lane
description: "Coordinate concurrent AI agent or multi-session development with arks by claiming disjoint file scopes, avoiding hot-file collisions, converting colliding parallel branches into stacked PRs, and choosing single-directory virtual lanes (arks lane) or shared-cache CoW workspaces on v2.x. Use when multiple agents or developers work on the same repository concurrently."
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

## 4. Optional `arks v2.x` Multi-Session Isolation: Virtual Lanes vs. Workspaces

On `arks` 2.x (with Kinetic enabled via `arks kinetic enable`), pick the lightest isolation tier that matches your build and directory needs:

| Need | Recommended `v2.x` Mechanism | Why |
|---|---|---|
| Disjoint edits in the **same checkout** (no duplicate build dir) | `arks lane create <name>` + `ARKS_LANE=<name>` | Isolates owned files/hunks inside one working directory; `arks lane commit <name>` leaves sibling lanes' uncommitted edits intact |
| Isolated compiler builds, lockfiles, or parallel test suites | `arks ws spawn <id> --cow --profile <name> [--share-cache]` | Dedicated CoW filesystem slice; pass `--share-cache` only when opt-in shared build caches (`target`, `.cargo`, `node_modules`) are safe |
| Zero-disk speculative edits or CI bots | `arks workspace spawn <id> --in-memory --from main` | Pure in-memory tree over the shared `.git/objects/` store |
| Linked OS checkout for external tools | `arks worktree add <path> <branch>` | Registered in `K-Journal` alongside `arks ws spawn --colocate` |

### Single-Directory Virtual Lane Quickstart (`arks lane`)

```sh
# 1. Create a lane and bind edits via intent lease (REQUIRED when concurrent sessions share a checkout)
arks lane create feat-auth --intent "OAuth token refresh"
export ARKS_LANE=feat-auth
arks lease acquire --path crates/auth --lane feat-auth --holder agent-01 --ttl 300 --intent "OAuth" --json

# 2. Inspect, assign, commit, toggle, or push only this lane's hunks
arks lane status --json
arks lane assign crates/auth/mod.rs --lane feat-auth
arks lane commit feat-auth -m "feat(auth): add token refresh"
arks lane unapply feat-auth   # snapshot & hide from disk without losing edits
arks lane apply feat-auth     # re-project onto the working tree
arks lane push feat-auth --onto main
```

- **Concurrent correctness rule:** In shared-checkout multi-session workflows, a scoped `arks lease acquire --path <prefix> --lane <name>` or explicit `arks lane assign` is **required for correctness** (ambient `ARKS_LANE` alone claims unleased edits by whichever session runs first). Set `[kinetic] require_lease = true` in `.arks/policy.toml` (`arks config arks.lane.requireLease true`) to enforce lease-only auto-attribution.
- Committed lane heads are pinned at `refs/arks/lanes/<name>` so stock `git gc --prune=now` preserves unintegrated commits, while `.git/index` stays synchronized with `HEAD`.
- Same-hunk overlap across two applied lanes fails closed on `arks lane commit` with zero partial commits and full `arks undo --preview` reversibility.
- Land disjoint commits onto live trunk without client-side retry loops via `arks push origin --onto main`, `arks lane push <name> --onto main`, or `arks swarm integrate --linear --onto main` on plain Git remotes (pass `--attach-head` and `--abandon-drafts` if integrating from a detached main-checkout draft, or enforce `[kinetic] draft_in_main_checkout = "deny"` in `.arks/policy.toml` so anonymous drafts stay isolated in `arks ws spawn` / `arks lane`).
