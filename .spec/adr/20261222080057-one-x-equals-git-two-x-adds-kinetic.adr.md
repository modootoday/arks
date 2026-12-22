---
id: adr:root/20261222080057
title: "1.x is equivalent to git, 2.x is 1.x with Kinetic on top"
status: active
created: 2026-12-22T08:00:57Z
updated: 2026-12-22T08:00:57Z
tags: [adr, governance, git-compat, symmetry, multi-branch, kinetic]
rel:
  depends_on: [adr:root/20261222050535, adr:root/20261222061017, sot:root/product-intent, sot:root/git-compat-surface]
---

# 1.x is equivalent to git, 2.x is 1.x with Kinetic on top

Date: **2026-12-22 UTC**. Decided by the owner. This is the aim, not a statement about the present code: many differences from git are known and open.

## Context

[[sot:root/product-intent]] asks for a drop-in replacement of `git`. Several documents and some code nevertheless kept arks stricter or looser than git "on purpose", for example by refusing a command that git runs. Reviews in December 2026 found further differences that nobody had decided. At the same time [[adr:root/20261222050535]] and [[adr:root/20261222061017]] bring the files and items of both lines together, without saying what the shared behaviour is measured against.

## Decision

1. **1.x is equivalent to git.** For every command, option and file format that git has, arks 1.x gives git's result: the same content in the repository and the work tree, the same exit status, the same output for programs, and messages with the same meaning. This holds where git refuses, where it goes on, and where it deletes.
2. **2.x is 1.x with Kinetic on top.** What both lines share behaves the same and has the same text. Kinetic and the other additions of 2.x live in paths of their own ([[adr:root/20261222061017]], Decision 5) and do not change what a git command does.
3. **A difference is open work.** It is written as "not yet as git", with git's behaviour, the version of git it was run with, and a way to repeat it. The words "on purpose" need a decision of the owner, listed below.
4. **Which git.** The reference is stock git as run in the comparison, with its version named. Where two versions of git differ, the text says which one is followed.
5. **Where git itself loses data by what looks like a fault,** nobody copies the loss and nobody decides alone: the case goes to the owner with a run. Until then arks keeps the data, and the text says "not yet as git".
6. **Order.** Losses of data first, then missing commands and options, then results and exit status, then texts. A fix lands on both lines, as a pair.

## Differences the owner has decided

| Case | git | arks |
| --- | --- | --- |
| `mv -k` with a directory that cannot be renamed because the target is not empty | exit 0; the directory is deleted with everything in it, also files that were never added (2.43.0, 2.47.3, 2.56.1). 2.34.1 ends with 0 as well and keeps the directory, but the index names a target that does not exist | ends with an error and keeps the directory |
| 2.x called as `arks`: the additional title and forge part of `status`, and the refusal of commits with content that looks like a key | not there | stays; called as `git`, the output and result are git's |

A new row needs a decision of the owner and a run.

## Consequences

- Refusals in the catalogue of concurrency scenarios that git does not have are withdrawn, group by group, document before code.
- Texts that call a difference "on purpose" without a row above are corrected when their file is next changed.
- A statement of equivalence needs a comparison with git for exactly that case. Counts of tests that do not compare with git do not support one.
- A more compatible 1.x can change what scripts written for arks saw before. Each such change has a line in the CHANGELOG.
