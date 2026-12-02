---
title: Migrating from Git, Jujutsu, or Sapling
description: Command cheat-sheet, behavioral differences, and rollback-safe adoption recipes for teams moving to Arks Kinetic from Git, Jujutsu (jj), or Sapling (sl)
nav_order: 55
sections:
  - commands
  - differences
  - recipes
  - {c: cta, name: next}
---

# Migrating from Git, Jujutsu, or Sapling

> [!NOTE]
> **v2.0 Next-Major Preview:** Arks Kinetic workflows (`arks draft`, `arks sl`, `arks absorb`, `arks undo`) ship on the [`v2.0`](https://github.com/modootoday/arks/tree/v2.0) development line (not included in `1.x` GA).

`arks` lets your team adopt stacked commits, non-blocking conflicts, full operation-log undo, and parallel multi-agent workspaces **without leaving standard `.git` repositories, breaking IDE/CI tooling, or installing Node.js**.

## Side-by-side command reference

| Workflow | Stock Git | Jujutsu (`jj`) | Sapling (`sl`) | `arks` (Arks Kinetic) |
|----------|-----------|----------------|----------------|-----------------------|
| Enable on existing repo | *(native)* | `jj git init --colocate` | `sl clone` | `arks kinetic enable` |
| Compact stack graph | `git log --graph --oneline` | `jj log` | `sl` | `arks sl` (or `arks sl --live`) |
| Start a new draft commit | `git checkout -b ...` | `jj new` | `sl commit` | `arks draft -m "..."` |
| Move up / down a stack | `git checkout HEAD~1` | `jj edit <rev>` | `sl next` / `sl prev` | `arks next` / `arks prev` |
| Amend & auto-restack | `git commit --amend` + `rebase` | `jj squash` / `jj describe` | `sl amend` | `arks amend` / `arks amend --to <id>` |
| Route hunks into stack | *(manual fixup + autosquash)* | `jj absorb` | `sl absorb` | `arks absorb [-n]` |
| Split / fold commits | `git rebase -i` | `jj split` / `jj squash` | `sl split` / `sl fold` | `arks split --paths ...` / `arks fold --from ... --into ...` |
| Multi-parent megamerge | `git merge --no-ff` | `jj new <rev1> <rev2>` | *(manual merge)* | `arks kinetic compose <rev1> <rev2>` (or `arks compose`) |
| Reconcile divergent change | *(manual cherry-pick)* | *(manual abandon/squash)* | *(manual)* | `arks kinetic converge [<change-uid>]` (or `arks converge`) |
| Inspect / resolve conflicts | `git status` (blocks checkout) | `jj resolve` | `sl resolve` | `arks conflict list` / `inspect` + edit & `arks amend` |
| Full undo / op history | `git reflog` (partial) | `jj undo` / `jj op log` | `sl undo` / `sl journal` | `arks undo [--preview]` / `arks op log` / `arks op restore <op>` |
| Query revisions | `git rev-list` | `jj log -r <revset>` | `sl log -r <revset>` | `arks revset '<expr>'` |
| Stacked PR submission | *(third-party CLI)* | *(bookmark push)* | `sl pr submit` | `arks stack submit --trunk main` / `arks stack sync` |
| Push without race retries | `git pull --rebase && git push` | `jj git push` | `sl push --to` | `arks push origin --onto main` |
| Interactive graph Web UI | `gitk` / external GUI | *(external)* | `sl web` (Node.js) | `arks ui` (single binary, zero Node.js; distinct from terminal `arks gui`) |
| Parallel agent workspaces | `git worktree add` | `jj workspace add` | *(multiple clones)* | `arks workspace spawn <id> --in-memory\|--cow` (alias `arks ws`) |
| Speculative agent sandboxes | *(manual)* | *(manual)* | *(manual)* | `arks sandbox fork` + `eval` + `arks swarm integrate` |
| Unified resource/intent leases | *(none)* | *(none)* | *(none)* | `arks lease acquire\|grant\|check\|release\|list --json` |
| Portable history sync | `git notes` (manual) | *(local op-log)* | *(local metalog)* | `arks history status\|export\|import\|sync [--json]` |
| Machine CLI catalog | *(none)* | *(none)* | *(none)* | `arks help --json` (`arks kinetic --help` for full Arks Kinetic map) |

## Key behavioral differences

1. **Zero `.git` pollution:** `arks` writes conflicted revisions as valid Git trees. Algebraic conflict manifests live strictly inside `.git/arks/kinetic/`. Stock `git fsck`, GitHub/GitLab pushes, and IDE plugins always see a standard Git repo.
2. **Portable history over stock Git & GitHub (`refs/notes/arks/meta`):** Kinetic mirrors `ChangeUid`, evolution predecessors, provenance, and attestation summaries into standard `git-notes(1)` without altering commit hashes or messages (working even under strict `arks.history.trailer = never` hook policies). Because `arks kinetic enable` sets `notes.rewriteRef = refs/notes/arks/*`, stock `git commit --amend` and `git rebase` carry metadata automatically; GitHub Squash & Merge lineage survives via `<!-- arks:meta ... -->` PR comments and recovers on new clones with `arks history sync`.
3. **Classic `git` & `gh` drop-in preserved:** Invoking `arks` as `git` (`alias git=arks` or `arks shim install`) or `gh` keeps strict classic behavior. Scripts, build tools, and CI never see unexpected Kinetic verbs or stdout changes.
4. **Guarded auto-snapshot safety:** Auto-snapshots enforce size fences, secret quarantine, and `.git/HEAD` stabilization. Large build artifacts and API keys are never committed silently into `.git/objects/`.
5. **Zero-Node single binary:** CLI, `arks serve`, and `arks ui` ship in one native Rust binary. They run with strict CSP (`default-src 'self'`) and need no Python or Node.js runtime.

## Adoption recipes

### Coming from Stock Git (zero-risk team rollout)
1. Start with classic drop-in (`alias git=arks` or `arks shim install`). Teammates and CI keep their normal Git workflows.
2. Opt in per repo with `arks kinetic enable` when you want `arks sl`, `arks absorb`, `arks undo`, and `arks ui`.
3. Roll back anytime. Because `.git/objects` and `.git/refs` stay standard Git, you can run `git` again without converting anything.

### Coming from Jujutsu (`jj`)
- Replace `jj git init --colocate` with `arks kinetic enable` inside any `.git` repo.
- Use `arks sl`, `arks draft`, `arks amend --to`, `arks absorb`, `arks revset`, and `arks undo --preview` with stable `ChangeUid` IDs (`k-...`). No `.jjconflict-*` files ever leak into Git tools or remotes.
- To resolve a conflict, run `arks conflict list` or `arks conflict inspect`, edit the file, and run `arks amend`. The fix propagates cleanly to descendant commits.

### Coming from Sapling (`sl`)
- Keep your `sl`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, and stacked-PR rhythm (`arks sl --live`, `arks stack submit`).
- Drop Node.js for the web UI (`arks ui`) and run directly on standard `.git` with GitHub, GitLab, or self-hosted `arks serve`.

## Next

[Arks Kinetic overview](../kinetic/) [Workspaces & monorepo scale](../kinetic-workspaces/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [Agent swarms & headless API](../kinetic-swarm/)
