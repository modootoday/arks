---
name: kinetic-flow
description: "Opt in to Arks Kinetic dual-plane Git-pure workflows on arks v2.x, navigate Smartlog (arks sl), drive single-path virtual lanes (arks lane) and ChangeUid-tracked bookmarks (arks bookmark), create drafts, amend ancestors with auto-restack, absorb hunks, handle non-blocking conflicts, undo safely with op-log, and preserve portable refs/notes/arks/meta history. Use when working in an arks v2 repository with Kinetic workflows enabled or opting into Kinetic on standard Git."
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v2"
---

# Arks Kinetic Daily Flow (`K-Flow`, `arks v2.x`)

Use **Arks Kinetic** for linear stacked development, single-directory virtual lanes, `ChangeUid`-tracked bookmarks, non-blocking conflict tracking, and full operation-log undo while keeping the repository 100% standard `.git` on disk (`git fsck --full --strict` clean).

## 1. Opt-In Boundary & Read-Only Safety

- Read-only inspection commands (`arks sl`, `arks kinetic status`, `arks lane list`, `arks lane status`, `arks bookmark list`, `arks revset`, `arks conflict list`, `arks op log`, `arks doctor`) never mutate a classic repository or create `.git/arks/kinetic/`.
- Opt in explicitly per repository before running mutating Kinetic workflows:

```sh
arks init --kinetic          # new repository
arks kinetic enable          # enable in place on an existing .git clone
arks kinetic status --json   # inspect active state, @, journal head, K-DAG, and leases
```

- Roll back cleanly at any time with `arks kinetic disable [--branch <name> | --detach] [--purge]` (removing `.git/arks/kinetic/` and `refs/arks/*` cleanly when `--purge` is set).

## 2. Everyday Stacked-Commit Loop

| Goal | Command | Notes |
|---|---|---|
| Inspect unified concurrency graph | `arks sl` / `arks sl --all` / `arks sl --live` | Surfaces stacks, virtual lanes, linked worktrees, and workspaces; `--live` adds PR/CI badges |
| Start & navigate drafts | `arks draft -m "..."` / `arks next` / `arks prev` | Supports `--intent`, `--task`, `--actor`, `--json`; guard shared primary checkouts with `[kinetic] draft_in_main_checkout = "warn"\|"deny"` in `.arks/policy.toml` |
| Amend ancestor & restack | `arks amend [--to <change-uid>]` | Automatically restacks descendants and advances matching `arks bookmark` targets; when integrating lanes onto trunk from a detached draft, `arks swarm integrate --onto main --attach-head --abandon-drafts` (configured via `[trunk] attach_head`) reattaches `HEAD` and prunes empty/integrated drafts |
| Auto-route working hunks | `arks absorb --dry-run` then `arks absorb` | Routes modified hunks straight to owning stack commits |
| Shape history non-interactively | `arks split --paths <p1,p2> -m "..."` / `arks fold --from <a> --into <b>` | Deterministic, script/agent-friendly (`--json`) |
| Multi-parent compose / diverge | `arks compose <rev1> <rev2> [-m "..."]` / `arks converge [<change-uid>]` | Algebraic non-modal `K-Merge` composition & rewrite convergence |

## 3. Single-Directory Virtual Lanes (`arks lane`)

Keep multiple independent tasks isolated inside one physical checkout without creating separate clones:

| Goal | Command | Notes |
|---|---|---|
| Create / inspect lanes | `arks lane create <name> [--from <rev>] [--intent <summary>] [--no-apply]` / `arks lane list` / `arks lane status [<name>]` | Manifests live in `.git/arks/kinetic/lanes/<lane>.json` (`git fsck` clean) |
| Bind files or line hunks | `arks lane assign <path-or-hunk-spec>... --lane <name> [--all-unassigned]` | Supports `<path>:<start>-<end>` hunk selectors; or set `ARKS_LANE=<name>` / `arks lease acquire --lane <name>` for auto-attribution |
| Commit or absorb one lane | `arks lane commit <name> -m <msg> [--all] [--amend]` / `arks lane absorb [--lane <name>] [--dry-run]` | Commits ONLY `<name>`'s owned files/hunks while leaving sibling applied lanes' uncommitted edits intact |
| Toggle / push a lane | `arks lane unapply <name>` / `arks lane apply <name>` / `arks lane push <name> [--onto <branch>]` | `unapply` snapshots & removes edits from disk losslessly; `apply` re-projects via `K-Merge` |

All subcommands also accept `arks kinetic lane <subcommand>` and `--json`. Overlapping same-hunk edits across lanes fail closed on `lane commit` with zero partial commits.

## 4. `ChangeUid`-Tracked Bookmarks (`arks bookmark`)

Bookmarks keep standard `refs/heads/<name>` bidirectionally synchronized with `K-Journal` `RepoView.refs` while surviving history rewrites via `ChangeUid`:

```sh
arks bookmark create feat/api -r @                 # bind bookmark + sync refs/heads/feat/api
arks bookmark track feat/api@origin                # configure remote tracking
arks bookmark list [--all] [--conflicted] --json   # inspect resolved or conflicted targets
arks bookmark move feat/api --to <rev>             # advance or resolve RefState::Conflicted (add --allow-backwards if non-FF)
arks bookmark rename feat/api feat/api-v2          # atomic rename in RepoView + refs/heads/*
arks bookmark delete feat/api                      # remove ref without deleting commits/journal history
```

Across `arks amend`, `arks absorb`, `arks split`, `arks fold`, `arks lane commit`, and `arks stack sync`, bookmarks follow the successor commit carrying the same `ChangeUid` automatically (and transition to `RefState::Conflicted` rather than dropping commits if external `git` diverges).

## 5. Non-Blocking Conflicts, Safe Undo & Guarded Snapshots

- Conflicts never block checkout or restacks (`0` `.jjconflict-*` tree leaks):
  - Inspect conflicts via `arks conflict list --json` and `arks conflict inspect [<rev>] --json`.
  - Resolve the conflicted working-tree files cleanly, then run `arks amend` to propagate the fix to descendants.
- Always preview destructive rollbacks before mutating refs or working trees:
  - Inspect `arks op log` and preview exact restoration targets with `arks undo --preview`.
  - Apply atomic undo/redo via `arks undo [--at-op <id>]` and `arks redo`, or restore a specific state via `arks op restore <op>`.
- Guarded auto-snapshots enforce a file-size fence, high-entropy secret quarantine, and valid `.git/HEAD` stabilization (`arks.hooks = auto|enforce|off`).

## 6. Portable History Over Stock Git & GitHub

Mirror Kinetic `ChangeUid` lineage, evolution predecessors, and verification attestations into standard `git-notes(1)` without changing commit hashes:

```sh
arks history status --json
arks history export
arks history sync origin --enable-auto
```

Stock `git` teammates can inspect `git log --notes=arks/meta -n 5` without installing `arks`, and `notes.rewriteRef = refs/notes/arks/*` preserves notes across plain `git commit --amend` and `git rebase`.
