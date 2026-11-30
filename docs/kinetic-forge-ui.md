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

In high-concurrency teams and multi-agent pipelines, classic `git pull --rebase && git push` creates an endless retry loop whenever trunk moves every few seconds. Kinetic Mode's **`K-Forge`** layer moves push-rebase onto the server, mirrors draft revisions for crash recovery, manages stacked pull requests across forges, and ships an embedded Zero-Node interactive graph UI inside the single `arks` binary.

## Server-side atomic `push --onto`

When multiple writers land disjoint edits onto `main` concurrently, `arks push --onto` submits your revision to `arks serve`, which performs an atomic in-memory algebraic rebase onto the live trunk tip under a serialized transaction:

```bash
# Land current revision atomically onto live main without client-side retry loops:
arks push origin --onto main

# Target a specific revision or emit machine-readable JSON for automation:
arks push origin --onto main --rev @ --json
```

- **Disjoint concurrent edits:** Land on the **first attempt** with zero non-fast-forward rejections.
- **Genuine overlapping conflicts:** Fail closed with `HTTP 409 Conflict` and a structured conflict report (unless `--allow-conflicts` is explicitly opted in), leaving trunk untouched and `git fsck --full --strict` clean.

## Commit Fabric (cross-machine & crash recovery)

Mirror local Kinetic draft commits into a private per-actor server namespace (`refs/arks/fabric/<actor>/*`) without polluting shared branches (canonical umbrella `arks kinetic fabric`, with flat alias `arks fabric` preserved):

```bash
# Mirror active local drafts to the remote Commit Fabric:
arks kinetic fabric sync

# List mirrored drafts on the server:
arks kinetic fabric list --json

# Recover a draft by ChangeUid on a fresh machine or after pod eviction:
arks kinetic fabric recover <change-uid> --checkout
```

## Stacked PRs & live Smartlog (`arks stack` & `arks sl --live`)

Author small, reviewable commits in a linear stack and synchronize their base branches and pull requests in one command — targeting `arks serve` natively, or GitHub and GitLab via `arks-hub` (also reachable via `arks kinetic stack`):

```bash
# Submit every draft commit in your stack as linked PRs targeting main:
arks stack submit --trunk main

# After amending or absorbing into a lower commit, restack and update all open PRs:
arks stack sync --trunk main

# Check stack status or enrich Smartlog with live PR, review, and CI badges:
arks stack status --json
arks sl --live
```

Pass `--provider github` or `--provider gitlab` (with `--repo owner/repo`) when synchronizing stacks against external forges; `arks serve` repositories auto-detect native stacked PR endpoints (`/api/v1/kinetic/stacks`).

## Embedded Zero-Node Kinetic Graph UI (`arks ui`)

Launch a local interactive commit graph, evolution diff viewer, and visual undo scrubber directly from the `arks` binary — **zero Node.js, zero npm, zero external CDNs**, enforced by strict Content Security Policy (`default-src 'self'`). Note that `arks ui` (or `arks kinetic ui`) is the browser-based Kinetic Graph UI, distinct from terminal `arks gui` (`git-gui`):

```bash
# Launch local Kinetic UI on 127.0.0.1 (auto-opens browser unless --no-open is passed):
arks ui

# Bind a specific port or run a non-blocking readiness check:
arks ui --host 127.0.0.1 --port 8787 --no-open
arks ui --check --json
```

Hosted repositories running under `arks serve` expose the exact same Zero-Node views directly inside the forge web interface:

| Route | Capabilities |
|-------|--------------|
| **`/graph`** | Interactive SVG/Canvas commit DAG, drag-and-drop non-blocking rebase (`POST /api/v1/kinetic/graph/rebase`), `ChangeUid` evolution inter-diffs (`GET /api/v1/kinetic/evolution/{uid}`), and visual `K-Journal` undo scrubber (`POST /api/v1/kinetic/graph/undo`) |
| **`/stacks`** | Native Stacked PR group viewer with per-commit status badges and atomic bottom-PR landing (`POST /api/v1/kinetic/stacks/{id}/land-bottom`) |
| **`/agents/topology`** | Live multi-agent workspace, lease, and swarm topology view (`GET /api/v1/kinetic/topology`) |

All mutating UI routes enforce RBAC, CSRF token verification, private-repository `401` hiding, and archived-repository `403` immutability. See [REST API reference](../rest-api/) and [Forge Web UI](../forge-web-ui/).

## Negotiated wire capability (`arks-kinetic-v1`)

`arks-protocol` and `arks-remote` negotiate an optional Git Protocol v2 capability (`arks-kinetic-v1`) to exchange `KineticEnvelope` metadata, lazy `K-DAG` segments, Commit Fabric syncs, and atomic `push --onto` payloads. Standard Git clients ignore the capability cleanly and continue speaking stock Smart HTTP / SSH without degradation.

## Clean-room verification receipts

| Verification suite | Docker clean-room result | Receipt |
|--------------------|--------------------------|---------|
| **32-agent `push --onto` & Commit Fabric** | **32/32** concurrent agents landed on first attempt (**`0`** race rejects); genuine conflict failed closed `409`; simulated pod crash recovered `100%` of drafts (**`0`** data loss); `git fsck` OK | [push --onto & fabric receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129172000-v200-g46-fabric-push-onto/receipt.json) |
| **Stacked PRs & Zero-Node UI security** | Drag-and-drop rebase (clean & non-blocking conflict), `ChangeUid` inter-diff, visual undo scrubber, GitHub/GitLab mock stack lifecycle, DAST XSS/CSRF/RBAC/Origin audit (**`0`** findings), 120-request Keep-Alive soak (**`fd_delta = 0`**) | [stacked PR & UI receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129175500-v200-g47-stacked-pr-and-ui-security/receipt.json) |

## Next

[Agent swarms & headless API](../kinetic-swarm/) [Kinetic Mode overview](../kinetic/) [Forge Web UI](../forge-web-ui/) [REST API reference](../rest-api/) [Forge security & auth](../forge-security/)
