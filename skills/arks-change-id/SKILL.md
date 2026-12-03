---
name: arks-change-id
description: Attach and preserve stable Arks-Change-Id commit trailers across commit --amend, rebase, and stacked PR restacking so revision history remains traceable across force-pushes. Use when amending commits, rebasing stacked branches, or maintaining auditable PR revision history.
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v1,v2"
---

# Stable `Arks-Change-Id` Trailer Hygiene

Standard Git commit hashes (`SHA-1`/`SHA-256`) change every time you `commit --amend` or `rebase` a stacked PR. Preserving an `Arks-Change-Id` trailer gives every logical change a stable identity across rewrites.

## 1. Trailer Format

Append an `Arks-Change-Id` trailer in the commit footer block (after a blank line):

```text
feat(api): add pagination for installed repositories

Paginates repository discovery across up to 10 pages per installation.

Arks-Change-Id: chg-7f3a9c2e1b4d
```

Format rules:
- Prefix `chg-` followed by 8-16 lowercase hex characters (generated once per logical change).
- One `Arks-Change-Id` per commit; never duplicate the trailer on amend.
- Place in the standard Git trailer block so `arks log` and forge tools parse it cleanly.

## 2. Preserving `Arks-Change-Id` Across Rewrites (`arks v1.x` & `v2.x`)

- **Amending a commit:** Run `arks commit --amend` without stripping the existing `Arks-Change-Id:` footer.
- **Rebasing / Restacking:** Standard `arks rebase` and `arks rebase --onto` preserve commit messages and their `Arks-Change-Id:` trailers automatically.
- **Squashing fixup commits:** Keep the primary commit's `Arks-Change-Id:` trailer in the final squashed message; discard temporary fixup trailers.
- **Splitting one commit into two:** Keep the original `Arks-Change-Id:` on the primary slice and generate a fresh `Arks-Change-Id:` for the newly extracted slice.

## 3. Verifying Before Push

```sh
arks log -n 5 --format="%h %s %(trailers:key=Arks-Change-Id,valueonly,separator= )"
```

Confirm every commit in your stack carries a stable, non-empty `Arks-Change-Id` before running `arks push --force-with-lease`.

## 4. Optional `arks v2.x` Kinetic Identity & Portable Notes

On `arks` 2.x:
- Every Kinetic revision carries a persistent 128-bit `ChangeUid` (`k-...`) alongside `Arks-Change-Id` trailers across `arks amend`, `arks absorb`, `arks split`, `arks fold`, and `arks stack sync`.
- Metadata, evolution predecessors, and verification attestations mirror automatically to standard `git-notes(1)` under `refs/notes/arks/meta` (`arks history status|export|import|sync`) without changing commit hashes or requiring teammates to install `arks`.
- For repositories with strict `commit-msg` hooks, `git config arks.history.trailer never` keeps `refs/notes/arks/meta` portability without trailer emission.
