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

Kinetic Mode's **`K-Agent`** layer provides deterministic, auditable revision primitives for autonomous multi-agent coding swarms — while keeping LLM orchestration strictly outside the core engine (see [arks agent](../agent/) for the optional LLM review extension).

## Deterministic revision substrate vs agent frameworks

![arks v2.0 Autonomous Multi-Agent Swarm Pipeline](../assets/diagrams/kinetic-swarm-pipeline.svg)

`arks` is **not** an LLM orchestrator or prompt framework. Instead, it gives any orchestrator or cloud coding agent four atomic building blocks on top of standard `.git` — all reachable both flat (`arks sandbox`, `arks swarm`, `arks workspace`, `arks lease`) and under the canonical `arks kinetic <cmd>` umbrella, with full machine introspection via `arks help --json`:

1. **Speculative ephemeral sandboxes (`arks sandbox` / `arks kinetic sandbox`)** — Fork isolated candidate environments in milliseconds (`--in-memory` or `--cow`), test candidates independently, and promote only verified winners.
2. **SHA-256-chained verification attestations** — Cryptographically link every test/linter execution (`exit_code`, `stdout_digest`, `tree_oid`, `change_uid`, `policy_id`) to its commit inside `.git/arks/v2/attestations/`.
3. **Atomic swarm fan-in (`arks swarm integrate` / `arks kinetic swarm integrate`)** — Collapse N parallel agent revisions onto a target branch using algebraic `K-Merge`, delegating only genuine overlaps as structured conflict tickets, with one-command wave rollback via `arks undo`.
4. **Zero-checkout Headless Commit API & unified leases (`arks lease`)** — Let stateless cloud agents inspect trees/blobs, stage patches, check merges, coordinate path/resource leases (`arks lease acquire|grant|check|release|list --json`), attest results, and commit over HTTPS with scoped RBAC Bearer tokens and **zero local clone**.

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

Discarded sandbox mutations remain auditable in `K-Journal` (`arks op log`), and any promoted revision can be undone atomically.

## Structured provenance & verification attestations

Every sandbox commit or draft can attach `--intent`, `--task`, and `--actor` metadata (or `ARKS_AGENT_*` environment variables). Verification runs recorded via `arks sandbox eval` or `POST /api/v1/kinetic/attest` chain via `prev_attest_oid` so downstream reviewers and CI policies can verify proof integrity and filter with Revsets:

```bash
arks revset 'agent("*") & verified()'
arks revset 'draft() & ~conflicts()'
```

## Multi-agent swarm fan-in (`arks swarm integrate`)

Fold completed work from multiple sandboxes or agent revisions into a single converged commit atop `main`:

```bash
# Atomically compose 4 agent sandboxes onto main:
arks swarm integrate bot-00,bot-01,bot-02,bot-03 --onto main --json

# If any unexpected regression surfaces, roll back the entire wave in one command:
arks undo
```

- **Non-overlapping edits:** Converge cleanly in a single atomic `K-Journal` transaction.
- **Overlapping edits:** Produce minimal, machine-readable conflict delegation descriptors (`--allow-conflicts` or structured conflict output) so a dedicated conflict-resolver agent or human reviewer can resolve them without blocking the rest of the swarm.

## Zero-checkout Headless Cloud Commit API

Stateless cloud coding agents running without persistent disks can interact with any `arks serve` repository purely over HTTPS using standard RBAC Bearer tokens:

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
| **24-agent autonomous swarm E2E** | **12** local speculative sandboxes + **12** headless cloud API agents = **24/24** converged cleanly (**12/12** cloud first-attempt success, **`0`** rejections, **24/24** SHA-256 attestation chains verified, conflict delegation tickets verified, 1-command wave rollback verified, RBAC & CSRF enforced, `git fsck` **`0`** errors) | [24-agent swarm E2E receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129182000-v200-g48-autonomous-swarm-e2e/receipt.json) |
| **Post-`v1.3.0` integrated prerelease** | All 10 Kinetic clean-room suites + `v1.x` non-regression + `--features vfs` + **`0/140`** OSV CVEs + **`0`** stubs/partials + **`0`** production `.unwrap()` | [integrated prerelease receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) |

## Next

[Kinetic Mode overview](../kinetic/) [Workspaces & monorepo scale](../kinetic-workspaces/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [REST API reference](../rest-api/) [arks agent](../agent/)
