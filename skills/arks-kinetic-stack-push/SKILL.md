---
name: arks-kinetic-stack-push
description: Land disjoint changes contention-free with server-side atomic push --onto, sync entire stacked PR chains (arks stack submit/sync/status), inspect live PR/CI Smartlog (arks sl --live), recover drafts with Commit Fabric, and inspect evolutions in the Zero-Node Graph UI (arks ui). Use when landing multi-session changes onto active trunks or managing Kinetic stacked PRs on arks v2.x.
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v2"
---

# Atomic `push --onto`, Kinetic Stacks, Fabric & `arks ui` (`K-Forge`, `arks v2.x`)

Eliminate client-side `git pull --rebase && git push` race retry loops on busy trunks, keep stacked PR chains synchronized in one command, and recover drafts across machines.

## 1. Server-Side Atomic `push --onto`

When multiple writers land disjoint edits onto a fast-moving trunk (`main`) hosted on `arks serve`:

```sh
arks push origin --onto main
arks push origin --onto main --rev @ --json
```

- **Disjoint files:** The server rebases in memory under one atomic lock and lands on the first try (`0` push rejects).
- **True overlap:** Fails closed (`HTTP 409 Conflict` with structured conflict metadata unless `--allow-conflicts` is specified), keeping trunk clean and `git fsck --full --strict` valid.

## 2. Linear Stacks to Linked PRs (`arks stack` + `arks sl --live`)

Manage an entire stack of commits as linked pull requests on `arks serve`, GitHub, or GitLab:

```sh
# Submit all draft commits in your current stack as chained PRs onto main:
arks stack submit --trunk main

# After amending or absorbing into lower commits, restack and update all open PRs:
arks stack sync --trunk main

# Inspect stack status or enrich Smartlog with live PR, review, and CI badges:
arks stack status --json
arks sl --live
```

Pass `--provider github` or `--provider gitlab` with `--repo owner/repo` when targeting external forges (`arks serve` repositories auto-detect `/api/v1/kinetic/stacks`). Both `arks stack` and `arks kinetic stack` are identical.

## 3. Cross-Machine Draft Recovery (`Commit Fabric`)

Mirror active local drafts into your private per-actor namespace (`refs/arks/fabric/<actor>/*`) without polluting shared branches:

```sh
arks kinetic fabric sync
arks kinetic fabric list --json
arks kinetic fabric recover <change-uid> --checkout
```

## 4. Zero-Node Kinetic Graph UI (`arks ui`)

Inspect commit graphs, `ChangeUid` evolution diffs, stacked PR lanes (`/stacks`), multi-agent lease topology (`/agents/topology`), and visual undo scrubbers directly from the native binary (distinct from terminal `arks gui`):

```sh
arks ui --host 127.0.0.1 --port 8787 --no-open
arks ui --check --json
```
