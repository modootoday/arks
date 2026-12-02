---
title: Stacks, push --onto & Kinetic UI
description: Server-side atomic push --onto, Commit Fabric draft recovery, forge-agnostic Stacked PRs, live Smartlog badges, and Zero-Node embedded arks ui
nav_order: 53
sections:
  - push-onto
  - fabric
  - stacks
  - ui
  - protocol
  - verification
  - {c: cta, name: next}
---

# Stacks, `push --onto` & Kinetic UI

> [!NOTE]
> **v2.0 Next-Major Preview:** Server-side `push --onto`, Commit Fabric, and Kinetic UI tabs ship on the [`v2.0`](https://github.com/modootoday/arks/tree/v2.0) development line (not included in `1.x` GA).

When a trunk branch moves every few seconds, classic `git pull --rebase && git push` traps teams in retry loops. Arks Kinetic (`K-Forge`) solves this on the server. It runs atomic push-rebase, mirrors draft commits for crash recovery, syncs stacked PRs, and embeds a Zero-Node graph UI inside the single `arks` binary.

## Server-side atomic `push --onto`

When writers touch different files on `main`, `arks push --onto` sends your change to `arks serve`. The server rebases it in memory onto the live trunk tip inside one atomic lock:

```bash
# Land current revision atomically onto live main without client-side retry loops:
arks push origin --onto main

# Target a specific revision or emit machine-readable JSON for automation:
arks push origin --onto main --rev @ --json
```

- **Disjoint edits:** Land on the **first try** with zero push rejects.
- **True overlaps:** Return `HTTP 409 Conflict` with a structured report (unless `--allow-conflicts` is set). Trunk stays untouched and `git fsck --full --strict` stays clean.

## Commit Fabric (cross-machine & crash recovery)

Mirror local drafts into a private per-actor namespace (`refs/arks/fabric/<actor>/*`). Shared branches stay clean. Use `arks kinetic fabric` (alias `arks fabric`):

```bash
# Mirror active local drafts to the remote Commit Fabric:
arks kinetic fabric sync

# List mirrored drafts on the server:
arks kinetic fabric list --json

# Recover a draft by ChangeUid on a fresh machine or after pod eviction:
arks kinetic fabric recover <change-uid> --checkout
```

## Stacked PRs & live Smartlog (`arks stack` & `arks sl --live`)

Write small, reviewable commits in a linear stack. One command syncs their base branches and pull requests on `arks serve`, GitHub, or GitLab (also reachable via `arks kinetic stack`):

```bash
# Submit every draft commit in your stack as linked PRs targeting main:
arks stack submit --trunk main

# After amending or absorbing into a lower commit, restack and update all open PRs:
arks stack sync --trunk main

# Check stack status or enrich Smartlog with live PR, review, and CI badges:
arks stack status --json
arks sl --live
```

Pass `--provider github` or `--provider gitlab` (with `--repo owner/repo`) for external forges. Repositories on `arks serve` auto-detect `/api/v1/kinetic/stacks`.

## Embedded Zero-Node Kinetic Graph UI (`arks ui`)

Launch a local graph viewer, evolution diff view, and visual undo scrubber right from the `arks` binary. It needs **zero Node.js, zero npm, and zero external CDNs**, guarded by strict CSP (`default-src 'self'`). Note that `arks ui` (`arks kinetic ui`) is the browser Kinetic Graph UI, distinct from terminal `arks gui`:

```bash
# Launch local Kinetic UI on 127.0.0.1 (auto-opens browser unless --no-open is passed):
arks ui

# Bind a specific port or run a non-blocking readiness check:
arks ui --host 127.0.0.1 --port 8787 --no-open
arks ui --check --json
```

Hosted repos under `arks serve` expose the exact same Zero-Node views in the forge web UI:

| Route | Capabilities |
|-------|--------------|
| **`/graph`** | Interactive SVG/Canvas graph, drag-and-drop rebase (`POST /api/v1/kinetic/graph/rebase`), `ChangeUid` evolution diffs, and visual undo scrubber. |
| **`/stacks`** | Stacked PR viewer with per-commit badges and atomic bottom-PR landing (`POST /api/v1/kinetic/stacks/{id}/land-bottom`). |
| **`/agents/topology`** | Live multi-agent workspace, lease, and swarm topology view (`GET /api/v1/kinetic/topology`). |

Every mutating route enforces RBAC, CSRF checks, private `401` hiding, and archived `403` locks. See [REST API reference](../rest-api/) and [Forge Web UI](../forge-web-ui/).

## Negotiated wire capability (`arks-kinetic-v1`)

`arks-protocol` and `arks-remote` negotiate an opt-in Git Protocol v2 capability (`arks-kinetic-v1`). It carries `KineticEnvelope` data, lazy change-graph segments, Commit Fabric syncs, and `push --onto` payloads. Standard Git clients ignore it and speak normal Smart HTTP or SSH.

## Clean-room verification receipts

| Verification suite | Docker clean-room result | Receipt |
|--------------------|--------------------------|---------|
| **32-agent `push --onto` & Commit Fabric** | **32/32** landed first try (`0` rejects); overlaps failed closed `409`; pod-crash drill recovered `100%` of drafts (`0` loss); `git fsck` OK. | [push --onto receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129172000-v200-g46-fabric-push-onto/receipt.json) |
| **Stacked PRs & Zero-Node UI security** | Drag-and-drop rebase, `ChangeUid` inter-diff, undo scrubber, GitHub/GitLab mock sync, DAST audit (`0` findings), 120-req Keep-Alive soak (`fd_delta=0`). | [stacked PR & UI receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129175500-v200-g47-stacked-pr-and-ui-security/receipt.json) |

## Next

[Agent swarms & headless API](../kinetic-swarm/) [Arks Kinetic overview](../kinetic/) [Forge Web UI](../forge-web-ui/) [REST API reference](../rest-api/)
