---
title: Agent swarms & headless API
description: Speculative sandboxes, SHA-256 verification attestation chains, multi-agent swarm fan-in, and zero-checkout Headless Cloud Commit API
nav_order: 54
sections:
  - model
  - sandbox
  - attestations
  - swarm
  - headless-api
  - verification
  - {c: cta, name: next}
---

# Agent swarms & headless API

Arks Kinetic gives multi-agent coding swarms safe, auditable Git primitives (`K-Agent`). LLM orchestration stays outside the core engine. See [arks agent](../agent/) for the optional review tool.

## Deterministic revision substrate vs agent frameworks

![Arks Kinetic Autonomous Multi-Agent Swarm Pipeline](../assets/diagrams/kinetic-swarm-pipeline.svg)

`arks` is **not** an LLM orchestrator or prompt framework. It gives any runner four atomic primitives on standard `.git` — available flat (`arks sandbox`, `arks swarm`, `arks workspace`, `arks lease`) or under `arks kinetic <cmd>`, with `arks help --json` for machine discovery:

1. **Ephemeral sandboxes (`arks sandbox`)** — Fork isolated test sandboxes in milliseconds (`--in-memory` or `--cow`). Run checks independently and promote only verified winners.
2. **SHA-256 verification attestations** — Link each test run (`exit_code`, `stdout_digest`, `tree_oid`, `change_uid`, `policy_id`) to its commit under `.git/arks/kinetic/attestations/` (and mirror summaries to `refs/notes/arks/meta` when `arks.history.notes` is enabled).
3. **Atomic swarm fan-in (`arks swarm integrate`)** — Combine parallel agent commits onto a target branch using non-blocking merges. True overlaps become conflict tickets, and `arks undo` rolls back the full wave in one command.
4. **Zero-checkout Headless Commit API & unified leases (`arks lease`)** — Cloud agents read trees, check merges, coordinate path leases (`arks lease acquire|check|release --json`), attach proofs, and commit over HTTPS with **no local clone**.

## Speculative sandboxes (`arks sandbox`)

```bash
# Fork 4 isolated in-memory candidate sandboxes from main (supports 1..256):
arks sandbox fork --count 4 --from main --prefix bot --in-memory --json

# Write edits and commit with structured intent and task provenance:
arks sandbox write bot-00 src/shard0.rs --content "pub fn shard0() -> bool { true }\n"
arks sandbox commit bot-00 -m "feat: implement shard 0" \
  --intent "add shard 0 handler" --task TASK-101 --actor bot-00

# Run a verification command and attach a SHA-256-chained attestation record:
arks sandbox eval bot-00 --policy unit-v1 -- cargo test --quiet

# Inspect active sandboxes, promote a winning candidate, or discard unused forks:
arks sandbox list
arks sandbox promote bot-00
arks sandbox discard bot-01
```

Discarded sandbox edits stay logged in the operation journal (`K-Journal`, via `arks op log`). You can undo any promoted commit atomically.

## Structured provenance & verification attestations

Any sandbox commit or draft accepts `--intent`, `--task`, and `--actor` flags (or `ARKS_AGENT_*` env vars). Runs logged with `arks sandbox eval` or `POST /api/v1/kinetic/attest` chain via `prev_attest_oid`. Reviewers and CI can verify the chain and query commits with revsets:

```bash
arks revset 'agent("*") & verified()'
arks revset 'draft() & ~conflicts()'
```

## Multi-agent swarm fan-in (`arks swarm integrate`)

Combine completed edits from multiple sandboxes into one commit atop `main`:

```bash
# Atomically compose 4 agent sandboxes onto main:
arks swarm integrate bot-00,bot-01,bot-02,bot-03 --onto main --json

# If any unexpected regression surfaces, roll back the entire wave in one command:
arks undo
```

- **Disjoint edits:** Merge cleanly inside a single atomic journal transaction.
- **Overlapping edits:** Emit compact conflict tickets (`--allow-conflicts` or JSON output). A resolver agent or human can fix those files without blocking the rest of the swarm.
- **Already-landed changes:** With `--linear`, a commit whose change the target already holds (for example a cherry-picked or rebased copy that landed first) is skipped and listed under `skipped` in `--json`, instead of being added again as an empty commit.

## Zero-checkout Headless Cloud Commit API

Stateless cloud agents without local disks can drive any `arks serve` repo over HTTPS using RBAC Bearer tokens:

```bash
# 1. Inspect a tree and read a blob at main:
curl -sS -H "Authorization: Bearer $ARKS_TOKEN" \
  "https://forge.example.com/api/v1/repos/acme/app/kinetic/tree?rev=main&path=src"

curl -sS -H "Authorization: Bearer $ARKS_TOKEN" \
  "https://forge.example.com/api/v1/repos/acme/app/kinetic/blob?rev=main&path=src/lib.rs"

# 2. Preview an algebraic merge check before committing:
curl -sS -X POST -H "Authorization: Bearer $ARKS_TOKEN" -H "Content-Type: application/json" \
  "https://forge.example.com/api/v1/repos/acme/app/kinetic/merge-check" \
  -d '{"base_rev":"main","ours_rev":"main","theirs_rev":"refs/heads/feature"}'

# 3. Create an attested commit with server-side auto_rebase onto main:
curl -sS -X POST -H "Authorization: Bearer $ARKS_TOKEN" -H "Content-Type: application/json" \
  "https://forge.example.com/api/v1/repos/acme/app/kinetic/commit" \
  -d '{
    "base_rev": "main",
    "target_ref": "refs/heads/main",
    "message": "feat(agent): add health probe",
    "actor": "cloud-agent-01",
    "intent": "expose readiness check",
    "task_ref": "TASK-204",
    "auto_rebase": true,
    "files": [{"path": "src/health.rs", "content": "pub fn ok() -> bool { true }\n"}]
  }'
```

Full 21-endpoint Kinetic REST table (including `patch`, `attest`, `stack`, `push-onto`, `fabric`, and `graph`): [REST API reference](../rest-api/).

## Clean-room verification receipts

| Autonomous swarm test | Docker clean-room result | Receipt |
|-----------------------|--------------------------|---------|
| **24-agent autonomous swarm E2E** | **24/24** converged (12 local sandboxes + 12 cloud API agents, `0` rejects), **24/24** SHA-256 proofs, conflict tickets & wave undo verified, `git fsck` `0` errors. | [24-agent swarm receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129182000-v200-g48-autonomous-swarm-e2e/receipt.json) |
| **Full `v2.0` Kinetic verification** | All **21/21** Kinetic, zero-coercion interop & engine integrity suites (**23** verbs incl. `history`), **0** `v1.x` regressions, **`0/140`** OSV CVEs, **`0`** prod `.unwrap()` (`/dev/fuse` host-gated). | [integrated](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) · [integrity](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json) |

## Next

[Arks Kinetic overview](../kinetic/) [Workspaces & monorepo scale](../kinetic-workspaces/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [REST API reference](../rest-api/)
