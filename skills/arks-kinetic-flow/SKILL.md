---
name: arks-kinetic-flow
description: Opt in to Arks Kinetic dual-plane Git-pure workflows on arks v2.x, navigate Smartlog (arks sl), create drafts, amend ancestors with auto-restack, absorb hunks, handle non-blocking conflicts, undo safely with op-log, and preserve portable refs/notes/arks/meta history. Use when working in an arks v2 repository with Kinetic workflows enabled or opting into Kinetic on standard Git.
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v2"
---

# Arks Kinetic Daily Flow (`K-Flow`, `arks v2.x`)

Use **Arks Kinetic** for linear stacked development, non-blocking conflict tracking, and full operation-log undo while keeping the repository 100% standard `.git` on disk (`git fsck --full --strict` clean).

## 1. Opt-In Boundary & Read-Only Safety

- Read-only inspection commands (`arks sl`, `arks kinetic status`, `arks revset`, `arks conflict list`, `arks op log`, `arks doctor`) never mutate a classic repository or create `.git/arks/kinetic/`.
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
| Inspect active stack graph | `arks sl` / `arks sl --all` / `arks sl --live` | `-r <revset>` filters view; `--live` enriches with PR/CI badges |
| Start & navigate drafts | `arks draft -m "..."` / `arks next` / `arks prev` | Supports `--intent`, `--task`, `--actor`, `--json` |
| Amend ancestor & restack | `arks amend [--to <change-uid>]` | Automatically restacks descendants, keeping `ChangeUid` stable |
| Auto-route working hunks | `arks absorb --dry-run` then `arks absorb` | Routes modified hunks straight to owning stack commits |
| Shape history non-interactively | `arks split --paths <p1,p2> -m "..."` / `arks fold --from <a> --into <b>` | Deterministic, script/agent-friendly (`--json`) |
| Multi-parent compose / diverge | `arks compose <rev1> <rev2> [-m "..."]` / `arks converge [<change-uid>]` | Algebraic non-modal `K-Merge` composition & rewrite convergence |

## 3. Non-Blocking Conflicts, Safe Undo & Guarded Snapshots

- Conflicts never block checkout or restacks (`0` `.jjconflict-*` tree leaks):
  - Inspect conflicts via `arks conflict list --json` and `arks conflict inspect [<rev>] --json`.
  - Resolve the conflicted working-tree files cleanly, then run `arks amend` to propagate the fix to descendants.
- Always preview destructive rollbacks before mutating refs or working trees:
  - Inspect `arks op log` and preview exact restoration targets with `arks undo --preview`.
  - Apply atomic undo/redo via `arks undo [--at-op <id>]` and `arks redo`, or restore a specific state via `arks op restore <op>`.
- Guarded auto-snapshots enforce a file-size fence, high-entropy secret quarantine, and valid `.git/HEAD` stabilization (`arks.hooks = auto|enforce|off`).

## 4. Portable History Over Stock Git & GitHub

Mirror Kinetic `ChangeUid` lineage, evolution predecessors, and verification attestations into standard `git-notes(1)` without changing commit hashes:

```sh
arks history status --json
arks history export
arks history sync origin --enable-auto
```

Stock `git` teammates can inspect `git log --notes=arks/meta -n 5` without installing `arks`, and `notes.rewriteRef = refs/notes/arks/*` preserves notes across plain `git commit --amend` and `git rebase`.
