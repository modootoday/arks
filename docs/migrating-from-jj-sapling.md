---
title: Migrating from Git, Jujutsu, or Sapling
description: Practical command cheat-sheet for developers moving to arks Kinetic Mode from Git, Jujutsu (jj), or Sapling (sl)
nav_order: 17
---

# Migrating from Git, Jujutsu, or Sapling

`arks` lets your team adopt modern stacked-commit, operation-log undo, and parallel multi-agent workflows **without leaving standard `.git` repositories or breaking IDE/CI tooling**.

## Side-by-Side Command Reference

| Workflow | Stock Git | Jujutsu (`jj`) | Sapling (`sl`) | `arks` (Kinetic Mode) |
|----------|-----------|----------------|----------------|-----------------------|
| Enable on existing repo | *(native)* | `jj git init --colocate` | `sl clone` | `arks kinetic enable` |
| Compact stack graph | `git log --graph --oneline` | `jj log` | `sl` | `arks sl` (or `arks sl --live`) |
| Start a new draft commit | `git checkout -b ...` | `jj new` | `sl commit` | `arks draft -m "..."` |
| Move up / down a stack | `git checkout HEAD~1` | `jj edit <rev>` | `sl next` / `sl prev` | `arks next` / `arks prev` |
| Amend & auto-restack | `git commit --amend` + `rebase` | `jj squash` / `jj describe` | `sl amend` | `arks amend` / `arks amend --to <id>` |
| Route hunks into stack | *(manual fixup + autosquash)* | `jj absorb` | `sl absorb` | `arks absorb` |
| Split / fold commits | `git rebase -i` | `jj split` / `jj squash` | `sl split` / `sl fold` | `arks split` / `arks fold` |
| Rebase onto target | `git rebase <dest>` | `jj rebase -d <dest>` | `sl rebase -d <dest>` | `arks compose --onto <dest>` |
| Inspect / resolve conflicts | `git status` (blocks checkout) | `jj resolve` | `sl resolve` | `arks conflict list` / `arks conflict resolve` |
| Full undo / op history | `git reflog` (partial) | `jj undo` / `jj op log` | `sl undo` / `sl journal` | `arks undo` / `arks op log` / `arks op restore <op>` |
| Query revisions | `git rev-list` | `jj log -r <revset>` | `sl log -r <revset>` | `arks revset '<expr>'` |
| Stacked PR submission | *(third-party CLI)* | *(bookmark push)* | `sl pr submit` | `arks stack submit` / `arks stack sync` |
| Push without race retries | `git pull --rebase && git push` | `jj git push` | `sl push --to` | `arks push origin --onto main` |
| Interactive graph Web UI | `gitk` / external GUI | *(external)* | `sl web` (Node.js) | `arks ui` (single binary, zero Node.js) |
| Parallel agent workspaces | `git worktree add` | `jj workspace add` | *(multiple clones)* | `arks ws spawn <id> --in-memory\|--cow` |
| Speculative agent sandboxes | *(manual)* | *(manual)* | *(manual)* | `arks sandbox fork` + `eval` + `arks swarm integrate` |

## Key Behavioral Differences to Know

1. **Zero `.git` Pollution:** Unlike colocated conflict-tree schemes, `arks` projects conflicted commits as valid standard Git trees and keeps conflict algebra strictly under `.git/arks/v2/`. Stock `git fsck --full --strict`, GitHub/GitLab pushes, and IDE Git plugins always see a pure Git repository.
2. **Classic `git` & `gh` Drop-In Preserved:** When invoked as `git` or `gh`, `arks` runs in strict compatibility mode so automated scripts, build tools, and CI pipelines behave identically to stock tools.
3. **Guarded Auto-Snapshot:** Automatic working-copy snapshotting in Kinetic Mode respects size fences and secret quarantine rules so multi-gigabyte build artifacts or API keys are never silently committed to `.git/objects/`.
4. **Zero-Node Single Binary:** Both CLI and `arks ui` / `arks serve` ship inside the single `arks` binary with no Python or Node.js runtime prerequisites.
