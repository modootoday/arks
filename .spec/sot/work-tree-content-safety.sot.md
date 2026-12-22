---
id: sot:root/work-tree-content-safety
title: Work-tree content safety
status: active
created: 2026-12-22T06:27:18Z
updated: 2026-12-22T06:50:17Z
tags: [work-tree, index, merge, checkout, rebase, data-loss, ring-7]
verify: manual
rel:
  depends_on:
    - sot:root/arks
    - sot:root/arks-index
    - sot:root/crate-architecture
    - sot:root/git-compat-surface
    - sot:root/structural-conventions
---

# Work-tree content safety

Version **0.2.0**. A command that writes or removes files in the work tree must not destroy content that exists nowhere else, unless the user gave that content up. This document owns that question for both release lines.

## Rule

### One owner

1. The module `crates/arks/src/cmd/overwrite.rs` (Ring 7) answers one question: *if exactly these paths are written and removed, which of them hold content that is saved nowhere else?* No command answers it with code of its own.
2. The caller passes a finished plan: the writes (path, object, mode) and the removals, computed from `HEAD` and the target tree or from a merge result. The module does not compare trees.
3. The other inputs are the index as it was before the operation, the ignore rules, and what the user gave up. There are four levels, each with what the one before it gives up:
   - nothing: every command without such an option;
   - unmerged paths: `--abort` and `--skip` of `merge`, `cherry-pick`, `revert` and `am`, and `reset --merge`. An edit to a path that the operation merged cleanly is not given up, and the command refuses;
   - local edits to tracked files: `switch --discard-changes`;
   - everything: `reset --hard`, `checkout -f`, and `--abort` and `--skip` of `rebase`, which git also resets hard.
4. The answer is either a value `Cleared` that owns the plan, or a list of paths, each with its reason. Only the module can create `Cleared`. Every function that writes or removes tracked files takes it by value and gets its paths from it, so a path that was not asked about cannot be written.
5. `Cleared` is made directly before the first write, after the merge result is known. A refusal leaves the work tree, the index and `HEAD` as they were.
6. The command turns the list into the message and the exit code of git.

### Which paths are in danger

7. **Tracked file.** In danger when it differs from its index entry in content, in mode while `core.fileMode` is on, or in the target of a link. The file counts as unchanged without being read only when size, modification time and change time equal the entry and the entry is older than the index file. In every other case the content decides, after the conversions that `add` applies (line endings, `ident`, the `clean` filter). A different change time alone is never a refusal, only a reason to read.
8. **Flags do not clear a path.** An entry with the skip-worktree or assume-unchanged bit is compared like any other. A file that is absent has nothing to lose.
9. **Unmerged path.** In danger, unless the caller gave it up.
10. **Untracked file.** In danger when a write needs its place, also when its content equals the new content, because git refuses there too. On a file system that ignores case the comparison ignores case as well: an untracked `Foo` is in the way of `foo`.
11. **Directory in the way of a file.** In danger when it holds any file that is not itself a removal of the plan. This covers a nested repository and a linked worktree without a rule of their own.
12. **File in the way of a directory.** An untracked file where the plan needs a directory is in danger.
13. **Removal.** A path is removed only when it is in the tree that is being changed (`HEAD` before the step). A path that is not there is not removed, and it does not stop the command: a file at that place belongs to the user.
14. **Ignored file.** The merge commands may replace an ignored file, as in git. `switch` and `checkout` keep refusing.

### Submodules and directories

15. When a submodule entry goes away, its directory is removed only if it is empty. A populated one stays, as in git.
16. When a submodule entry comes, an existing directory is kept as it is. An untracked file at that place is in danger.
17. A repository inside the work tree (a populated submodule, a nested repository, a linked worktree) is never removed or replaced, whatever the user gave up. The command refuses before its first write and names the directory. Git 2.43.0 deletes such a repository with its history in some of these cases, also at `reset --hard`; arks is stricter on purpose.
18. When the user gave up everything and a directory is in the way of a file, the answer names each untracked or ignored file in it that has to go. The writer removes exactly those files and then the empty directories. Nothing is removed recursively. `clean` decides per entry in the same way.

### State of the change

19. The module is introduced in steps. Until the last one, `two_way_switch` in `switch_tree.rs` and `reset` in `working_tree.rs` answer the question with their own code. No path is checked by both. A step that moves a caller deletes the check it replaces in the same change ([[sot:root/structural-conventions]], S3).
20. Both release lines carry the same text of the module (Y1).

### Not covered here

- Commands that select paths the user names (`restore`, `checkout -- <path>`, `rm`, `mv`, `apply`, `clean`): they decide themselves which content is given up.
- Whether the tree is clean, or the index equals `HEAD`: preconditions of single commands.

## Why

Released 1.3.16 and 2.2.5 lose untracked files and local edits in `merge`, `rebase`, `pull --rebase`, `cherry-pick`, `revert`, `read-tree` and `checkout`, mostly with exit status 0 (issues #1213, #1220, #1236, #1237). Each command had a check of its own, or none, and each check left out other cases. A writer that cannot be called without the answer removes the possibility to forget it.

Git answers the same question in one place, the tree unpacking behind these commands. The behaviour, not the code, is the reference: <https://git-scm.com/docs/git-read-tree> (two tree merge), <https://git-scm.com/docs/git-checkout> (`--overwrite-ignore`), <https://git-scm.com/docs/git-merge> (pre-merge checks).

## Verification

1. Every rule from 7 to 17 has a test that runs the same steps with stock git and compares the exit code, the file, the index and `HEAD`. Rules 14 (for `switch` and `checkout`) and 17 are stricter than git; their tests state arks' own result.
2. The rule for case has its tests on Windows and macOS.
3. A direct call of a function that writes tracked files without `Cleared` does not compile, or fails the lint where the function belongs to a published crate.
4. `spec check` is clean for this document.
