---
name: merge-order
description: "Analyze open PR stacks, Depends on #N chains, and file overlaps to compute a conflict-free merge sequence and cleanly restack downstream branches after each merge. Use when merging multiple open PRs or resolving stacked PR queues."
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v1,v2"
---

# Conflict-Free Merge Ordering with `arks`

Merging stacked or overlapping PRs out of order causes avoidable merge conflicts, broken CI on downstream branches, and wasted review cycles. Compute and execute a deterministic merge order.

## 1. Inspect the Active Queue

```sh
arks fetch origin
arks pr list --state open
```

Note: `arks hub pr ...` is an equivalent alias for `arks pr ...`.

For each open PR, record:
1. Target `base` branch and `head` branch.
2. Any explicit `Depends on #<N>` / `Blocked by #<N>` declarations in the PR body.
3. Modified files (`arks diff --name-only origin/<base>...origin/<head>`).

## 2. Compute the Topological Merge Order

Order PRs using these strict priority rules:

1. **Base-first (bottom of stack):** A PR targeting `main` with no unsatisfied `Depends on #N` MUST merge before any PR stacked on its `head` branch or declaring `Depends on #<this-pr>`.
2. **Smallest / lowest-blast-radius first among peers:** When two independent PRs share an overlapping file, merge the smaller or foundation PR first (e.g., schema/types/config before feature UI).
3. **Green CI required:** Never advance a downstream PR before its parent PR is green and merged.

## 3. Post-Merge Restack & Cleanup Loop

After merging parent PR `#A` into `main`:

```sh
arks fetch origin
# For each direct child PR #B previously targeting #A's branch:
arks checkout <child-branch>
arks rebase --onto origin/main <old-parent-branch> <child-branch>
arks push --force-with-lease origin <child-branch>
# Retarget PR #B base branch to `main` and re-verify CI before merging #B
```

Delete merged remote/local parent branches once all children have been restacked onto `origin/main`.

## 4. Optional `arks v2.x` Kinetic Stack Convergence

On `arks` 2.x:
- Inspect live PR and CI readiness on a linear stack with `arks sl --live` and `arks stack status --json`.
- Combine independent parallel branches non-modally with `arks kinetic compose <rev1> <rev2>` (`arks compose`), or reconcile divergent rewrites sharing one `ChangeUid` with `arks kinetic converge [<change-uid>]`.
- After upstream landings, update and restack downstream PR chains with `arks stack sync --trunk main` (or `arks rebase --onto`), and roll back a mistaken integration wave in one atomic step via `arks undo --preview` / `arks undo`.
