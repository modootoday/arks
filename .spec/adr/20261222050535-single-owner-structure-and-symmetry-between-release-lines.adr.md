---
id: adr:root/20261222050535
title: "Single owner per responsibility, and a symmetric shared core on 1.x and 2.x"
status: active
created: 2026-12-22T05:05:35Z
updated: 2026-12-22T07:00:00Z
tags: [adr, governance, structure, modular, anti-fragmentation, multi-branch, symmetry, maintenance]
rel:
  depends_on: [sot:root/crate-architecture]
---

# Single owner per responsibility, and a symmetric shared core on 1.x and 2.x

Date: **2026-12-22 UTC**, amended the same day: full symmetry is the goal and comes first (see Amendment), and with the rules found in the first lanes (see Rules from the first lanes). Decided by the owner. Everything below is **Design**: no check named here exists yet, and nothing is Claimed or Verified.

## Context

[[sot:root/structural-conventions]] already asks for one owning implementation per responsibility (rule 18), context directories (rules 14 and 15) and no catch-all modules (rule 19). It is `verify: manual`, and no CI job checks it.

Counted on 2026-12-22 over `crates/*/src/**/*.rs`, inline test modules included, at `v1.0` `2946c89a`, `v2.0` `a488faa0` and `main` `480609dc`:

| Measure | `v1.0` | `v2.0` |
| --- | --- | --- |
| Source files | 417 | 638 |
| Files over 1,000 lines | 60 | 133 |

- 404 files exist at the same path on both lines. 147 of them are identical and 257 differ. 13 files exist only on `v1.0`.
- `main` and `v2.0` differ in one source file, which holds version strings.
- Several helpers with the same name exist in more than one file. Whether they do the same is a question for the audit; a name does not prove it.

Two costs follow. A change to a behaviour that has several implementations has to find all of them. A change to shared code has to be made twice, in files that differ for reasons nobody recorded.

## Decision

1. **One owner.** Each responsibility has one owning module, placed by the rings of [[sot:root/crate-architecture]]. Callers say what they want done; how it is done, and under which rules, is decided in the owner only. When an owner is introduced, the copies it replaces are deleted in the same series, not wrapped.
2. **Shared core is symmetric.** Code that both 1.x and 2.x contain has the same file path, module boundary, function names and text on both lines. The goal is that no shared source file differs, except for the cases in Decision 5 and the connecting file in Decision 3.
3. **2.x features stay apart.** Code for a feature that only 2.x has lives in its own modules, not inside shared files. Features that are inside shared files today move out; after that, 2.x grows only in its own paths. Where shared code has to call a 2.x feature, one small connecting file per crate does it; on 1.x that file has the same signatures and does nothing. The feature freeze of `v1.0` stays: symmetry is about structure and adds no feature to 1.x.
4. **Changes to shared code come in pairs.** The 2.x change lands first, then the `v1.0` change as its own pull request. If one line does not need the change, the pull request says why. Fixes needed on both lines may land together or in either order; the pair is still recorded.
5. **Limits on 1.x.** Stability of 1.x comes before symmetry.
   - An alignment that would change the behaviour of 1.x is not made; the file stays on the list of differences with that reason.
   - The 1.x library crates are published, and none of them is documented as internal. An item that can be reached through the public API of a published 1.x crate keeps its path and signature. Alignment inside a crate is free; moving or renaming such an item goes on the list with that reason.
   - Declaring a crate internal is a separate decision of the owner.
6. **Refactoring does not change behaviour.** Commits that only move code are separate from commits that change calls. A pull request has one concern. The test suite, including the comparisons with stock Git, passes before and after.
7. **`main`** follows `v2.0` through the existing ports and needs no list of its own.
8. **Checks, introduced as a ratchet.** The state of the day the check lands goes into a committed baseline. The baseline may shrink. New or grown entries fail required CI. There is no rewrite of everything at once.
   - *Structure:* file length, function length, duplicated blocks, dependency direction between crates, catch-all module names. Existing tools are preferred to home-made ones; a new tool passes the dependency policy first.
   - *Symmetry:* each shared file that differs between the lines has a row with its path and one reason: connecting file, behaviour of 1.x, public API of 1.x, or a pending pair with the number of its issue or pull request. Differences that exist when the check lands may be listed as `not classified yet`; no row may be added in that state, except for files split out of a listed file. A difference without a row fails.
   - Until a check exists, its rule is a review rule, and the SoT says so.
9. **End of life of 1.x** (planned: 2027-11-30). Decisions 2, 4 and 5 and the symmetry list end with the line. The module boundaries and the other decisions stay.

## Amendment, 2026-12-22

The first text allowed lasting differences with a recorded reason, and put the checks before the alignment. The owner decided:

- Full structural symmetry of `v1.0` and `v2.0` is the goal, and the alignment is the first work item. The checks follow as soon as there is a gap, and show the progress as a number that falls.
- The alignment runs in parallel lanes. Each lane owns a fixed set of files; no file belongs to two lanes. An integrator reviews the lanes, runs the full test suite, and opens the pull requests within the existing caps.
- Progress is reported as three numbers: shared files that are equal, shared files that differ, and files that exist only on `v1.0`. At the start they are 147, 257 and 13. Splitting a file can raise the second number for a time.

## Rules from the first lanes, 2026-12-22

- **The better text wins, whichever line has it.** Before a text is replaced, the history of its lines is read on both lines. A deliberate change on either line is not undone; the other line takes it.
- **Help and messages.** `v1.0` takes the 2.x wording where it only informs and is true on `v1.0`. Text that Git prints too follows Git on both lines. Machine-readable output, exit codes and formats stay, and so does text that a test, a hook or a documented example matches, unless its pull request says otherwise.
- **Module lines.** A `mod` or `pub use` line that names a module file missing on `v1.0` does not count as a difference. The check derives this from the files; there is no list by hand, and no other line is exempt.
- **Different formats.** Where the format on disk or on the wire differs between the lines, the file that implements it is recorded as "behaviour of 1.x", and the row names the format. Its signatures are equal, which the check compares; it is a file of its own, as small as possible, and the logic around it is shared.

## Order

1. This ADR and the SoT text, on `v2.0`, `v1.0` and `main`.
2. On `v1.0`: the files that exist only there take the layout of 2.x, and files that differ only in form take the 2.x text.
3. On `v1.0`: fixes that only 2.x has, crate by crate, each with its test.
4. On `v2.0`: features move out of shared files, tried in one crate first.
5. The structure ratchet and the symmetry list, each as its own pull request per line, in a gap between these steps.
6. Further refactoring, one concern at a time. The audit gives the order.

## Consequences

- A change to shared behaviour becomes a change in one place, made twice in the same form.
- Automatic ports apply more often, since the files are closer.
- `v1.0` receives refactoring pull requests. The label `port/all-active` skips `refactor` on a feature-frozen line, so these carry `port/v1.0` or are opened by hand.
- For a time, work goes into structure instead of features.

## Alternatives

- **Leave `v1.0` as it is and only fix defects there.** Less change on the maintenance line, but each fix to shared code stays a hand port until 2027-11-30.
- **Align everything in one step.** The review of such a change would not be meaningful, and a regression in it hard to find.
- **Rules without checks.** This is the state described in Context.
- **Shared crates in one place, used by both lines.** The lines release independently from their own branches; a shared source would tie their releases together.

## Verification

`spec check` for this document and the ones it changes. The checks of Decision 8 bring their own tests: a new violation fails, and a removed one can be taken out of the baseline.
