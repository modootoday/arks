---
title: REST API reference
description: GitHub-compatible /repos/* and arks-native /api/v1/* REST endpoints served by arks serve
nav_order: 62
sections:
  - auth
  - github-compat
  - native
  - kinetic
  - errors
  - {c: cta, name: next}
---

# REST API reference

`arks serve` exposes three HTTP API groups on one port:

- **GitHub-compatible endpoints** (`/repos/{owner}/{repo}/*`) used by `arks pr`, `arks issue`, and `arks api`.
- **Native ops endpoints** (`/api/v1/leases`, Git LFS, `/healthz`, and `/metrics`).
- **21 Arks Kinetic endpoints** (`/api/v1/kinetic/*` or `/api/v1/repos/{owner}/{repo}/kinetic/*`) for atomic `push --onto`, Commit Fabric, Stacked PRs, Graph UI actions, and headless agent commits.

`arks serve` answers on two listeners. The main listener (`--listen`, for example `127.0.0.1:8080`) serves the Web UI, Git, Git LFS, and every route below unless it is marked ‡. Routes marked ‡ are currently served only by the forge API listener (`--forge-listen`, default `127.0.0.1:3920`).

Machine-readable schema: [OpenAPI 3.1 specification (`/assets/data/openapi.json`)](../assets/data/openapi.json).

## Authentication

Pass a Personal Access Token (PAT) via `Authorization: Bearer <token>` or HTTP Basic auth, or invoke through the built-in `arks api` client:

```bash
# Using curl:
curl -sS -H "Authorization: Bearer $ARKS_TOKEN" \
  http://127.0.0.1:8080/repos/acme/demo/issues

# Using arks api (pure-Rust --jq filtering built in):
arks api repos/acme/demo/issues --jq '.[].title'
```

## GitHub-compatible endpoints (`/repos/{owner}/{repo}/*`)

| Resource | Methods | Purpose |
|----------|---------|---------|
| `/repos/{o}/{r}/issues` | `GET`, `POST` | List or create issues |
| `/repos/{o}/{r}/issues/{n}` | `GET`, `PATCH` | Read or update issue state/title/body |
| `/repos/{o}/{r}/issues/{n}/comments` | `GET` ‡, `POST` | List or post issue/PR comments |
| `/repos/{o}/{r}/pulls` | `GET`, `POST` | List or open pull requests |
| `/repos/{o}/{r}/pulls/{n}` ‡ | `GET`, `PATCH` | Read or update a pull request |
| `/repos/{o}/{r}/pulls/{n}/merge` ‡ | `PUT` | Merge a PR (honors branch protection & draft guard) |
| `/repos/{o}/{r}/releases` | `GET`, `POST` | List or publish releases with SHA-256 assets |
| `/repos/{o}/{r}/statuses/{sha}` ‡ | `GET`, `POST` | Read or post commit CI statuses |
| `/repos/{o}/{r}/rulesets` ‡ | `GET`, `POST` | List or create push/merge rulesets |
| `/repos/{o}/{r}/actions/runs` | `GET` | List local async Actions workflow runs |

## arks-native endpoints (`/api/v1/*` and ops)

| Endpoint | Methods | Purpose |
|----------|---------|---------|
| `/api/v1/leases` | `GET`, `DELETE` | Inspect active multi-session revision leases or force-unlock a stale lease |
| `/info/lfs/objects/batch` | `POST` | Native Git LFS Batch API |
| `/info/lfs/objects/{oid}` | `GET`, `PUT` | Streaming SHA-256 LFS object transfer |
| `/info/lfs/verify` | `POST` | LFS upload verification callback |
| `/healthz` | `GET` | Liveness / readiness probe |
| `/metrics` | `GET` | Prometheus-format server metrics |

## Arks Kinetic & Headless Agent API (`/api/v1/kinetic/*`)

These routes work in both single-repo mode (`/api/v1/kinetic/<subpath>`) and multi-repo mode (`/api/v1/repos/{owner}/{repo}/kinetic/<subpath>`). Every route hides private repos (`401`). Non-`GET` writes also check RBAC roles, browser CSRF tokens, and archived-repo locks (`403`).

| Subpath | Method | Purpose |
|---------|--------|---------|
| `push-onto` | `POST` | Server-side atomic in-memory rebase and push onto live trunk (`409` on genuine overlap unless opted in) |
| `fabric/sync` | `POST` | Mirror local draft revisions into private per-actor Commit Fabric namespace |
| `fabric/list` | `GET` | List mirrored Commit Fabric drafts (`?actor=...`) |
| `fabric/recover/{uid}` | `GET` | Recover a mirrored draft by `ChangeUid` across machines or after pod eviction |
| `stacks` | `GET`, `POST` | List or submit/update native Stacked PR groups |
| `stacks/{id}/land-bottom` | `POST` | Atomically land the bottom PR in a stack and restack remaining items |
| `badges` | `GET` | Live PR, review, and CI status badges consumed by `arks sl --live` |
| `graph` | `GET` | Query commit DAG nodes, `ChangeUid`s, and conflict metadata for `/graph` & `arks ui` |
| `graph/rebase` | `POST` | Non-blocking drag-and-drop algebraic rebase executed server-side |
| `graph/undo` | `POST` | Visual operation-journal undo scrubber mutation |
| `evolution/{uid}` | `GET` | Retrieve revision evolution lineage and inter-diff metadata for a `ChangeUid` |
| `topology` | `GET` | Live multi-agent workspace, lease, and swarm topology snapshot |
| `tree` | `GET` | Headless read of tree entries at `?rev=...&path=...` (zero local checkout) |
| `blob` | `GET` | Headless read of blob content at `?rev=...&path=...` |
| `patch` | `POST` | Stage a headless file-edit overlay against a base revision and compute resulting tree OID |
| `merge-check` | `POST` | Run server-side algebraic `K-Merge` conflict check across `base_rev`, `ours_rev`, `theirs_rev` |
| `commit` | `POST` | Create a headless attested commit with `intent`/`task_ref` provenance and optional `auto_rebase: true`; without `base_rev` it stands on the target branch |
| `attest` | `GET`, `POST` | List or append SHA-256-chained verification attestations (`prev_attest_oid`) |
| `stack` | `POST` | Submit a Stacked PR directly from headless cloud agent commits |

Examples and workflows: [Stacks, `push --onto` & Kinetic UI](../kinetic-forge-ui/) and [Agent swarms & headless API](../kinetic-swarm/).

## Status codes and guardrails

| Code | Meaning |
|------|---------|
| `401 Unauthorized` | Missing/invalid credentials, revoked global session, or unauthenticated access to a `private` repository |
| `403 Forbidden` | Insufficient RBAC role, CSRF failure, or write attempt against an **archived** repository |
| `404 Not Found` | Headless `commit` with a `base_rev` that does not exist; one that is not a commit is `400` (nothing moves) |
| `409 Conflict` | Genuine overlapping edit on atomic `push-onto` or headless `commit` with `auto_rebase` (fails closed) |
| `413 Payload Too Large` | Request body exceeded configured server limit |
| `429 Too Many Requests` | Rate limit triggered (for example repeated login attempts) |
| `503 Service Unavailable` | Server overload (concurrency cap reached) |

## Next

[Agent swarms & headless API](../kinetic-swarm/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [Forge Web UI](../forge-web-ui/) [Forge security & auth](../forge-security/)
