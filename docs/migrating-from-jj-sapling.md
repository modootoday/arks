---
title: Migrating from Git, Jujutsu, or Sapling
description: Command cheat-sheet, behavioral differences, and rollback-safe adoption recipes for teams moving to arks Kinetic Mode from Git, Jujutsu (jj), or Sapling (sl)
nav_order: 55
sections:
  - commands
  - differences
  - recipes
  - {c: cta, name: next}
---

# Migrating from Git, Jujutsu, or Sapling

`arks` lets your team adopt stacked commits, non-blocking conflicts, full operation-log undo, and parallel multi-agent workspaces **without leaving standard `.git` repositories, breaking IDE/CI tooling, or installing Node.js**.

## Side-by-side command reference

| Workflow | Stock Git | Jujutsu (`jj`) | Sapling (`sl`) | `arks` (Kinetic Mode) |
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
| Machine CLI catalog | *(none)* | *(none)* | *(none)* | `arks help --json` (`arks kinetic --help` for full v2.0 map) |

## Key behavioral differences

1. **Zero `.git` pollution:** Unlike colocated conflict-tree schemes, `arks` projects conflicted revisions as valid standard Git trees and stores algebraic conflict manifests strictly under `.git/arks/v2/`. Stock `git fsck --full --strict`, GitHub/GitLab pushes, and IDE Git plugins always observe a pure Git repository.
2. **Classic `git` & `gh` drop-in preserved:** Invoking `arks` as `git` (`alias git=arks` or `arks shim install`) or `gh` keeps strict classic compatibility so automated scripts, build tools, and CI pipelines never see unexpected Kinetic verbs or stdout changes.
3. **Guarded auto-snapshot safety:** Automatic working-copy snapshotting enforces size fences, high-entropy secret quarantine, and `.git/HEAD` stabilization so multi-gigabyte build artifacts or API keys are never silently committed into `.git/objects/`.
4. **Zero-Node single binary:** CLI, `arks serve`, and interactive `arks ui` ship inside one native Rust binary with strict CSP (`default-src 'self'`) and zero Python or Node.js runtime dependencies.

## Adoption recipes

### Coming from Stock Git (zero-risk team rollout)
1. Start with classic drop-in (`alias git=arks` or `arks shim install`) — teammates and CI keep existing Git workflows unchanged.
2. Opt in per repository with `arks kinetic enable` when you want `arks sl`, `arks absorb`, `arks undo`, and `arks ui`.
3. Roll back anytime: because `.git/objects` and `.git/refs` stay 100% stock Git, you can continue using `git` immediately without exporting or converting repositories.

### Coming from Jujutsu (`jj`)
- Replace `jj git init --colocate` with `arks kinetic enable` inside any existing `.git` repository.
- Use `arks sl`, `arks draft`, `arks amend --to`, `arks absorb`, `arks revset`, and `arks undo --preview` with stable Crockford Base32 `ChangeUid` identifiers (`k-...`) — without worrying about `.jjconflict-*` entries leaking into Git tools or remotes.
- When resolving a non-blocking conflict, inspect paths via `arks conflict list` / `arks conflict inspect`, edit the conflicted file, and run `arks amend` to propagate the resolution cleanly across descendant commits.

### Coming from Sapling (`sl`)
- Keep your familiar `sl`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, and stacked-PR rhythm (`arks sl --live`, `arks stack submit`), while dropping Node.js requirements for the interactive web UI (`arks ui`) and running directly on standard `.git` with GitHub, GitLab, or self-hosted `arks serve`.

## Next

[Kinetic Mode overview](../kinetic/) [Workspaces & monorepo scale](../kinetic-workspaces/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [Agent swarms & headless API](../kinetic-swarm/) [Quickstart & migration](../quickstart-migration/)
