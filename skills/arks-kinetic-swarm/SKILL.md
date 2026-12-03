---
name: arks-kinetic-swarm
description: Run speculative multi-agent sandboxes (arks sandbox fork/write/commit/eval/promote), attach SHA-256 verification attestations, fan-in waves atomically with arks swarm integrate, query revision graphs with arks revset, and use zero-checkout Headless Cloud Commit APIs. Use when orchestrating parallel AI candidates or verified agent swarms on arks v2.x.
license: MIT OR Apache-2.0
metadata:
  author: modootoday
  arks-lines: "v2"
---

# Speculative Sandboxes, Attested Swarms & Revsets (`K-Agent`, `arks v2.x`)

Fork isolated candidate sandboxes in milliseconds, attach cryptographic SHA-256 test/verification attestations, and integrate verified waves atomically onto target branches with one-command rollback.

## 1. Speculative Sandboxes (`arks sandbox`)

```sh
# Fork N isolated in-memory candidates from main (supports 1..256):
arks sandbox fork --count 4 --from main --prefix bot --in-memory --json

# Write edits and record structured intent/task/actor provenance:
arks sandbox write bot-00 src/shard0.rs --content "pub fn shard0() -> bool { true }\n"
arks sandbox commit bot-00 -m "feat: implement shard 0" \
  --intent "add shard 0 handler" --task TASK-101 --actor bot-00

# Run verification and chain a SHA-256 attestation record under .git/arks/kinetic/attestations/:
arks sandbox eval bot-00 --policy unit-v1 -- cargo test --quiet

# Inspect active sandboxes, promote winner, or discard losing forks:
arks sandbox list --json
arks sandbox promote bot-00
arks sandbox discard bot-01
```

Discarded sandboxes remain auditable in `arks op log`, and promoted commits can be rolled back atomically via `arks undo --preview` / `arks undo`.

## 2. Atomic Swarm Fan-In (`arks swarm integrate`)

Combine multiple candidate sandboxes onto one target branch inside a single atomic journal transaction:

```sh
arks swarm integrate bot-00,bot-01,bot-02,bot-03 --onto main --json
```

- **Disjoint edits:** Converge cleanly into one integrated result.
- **Overlapping edits:** Pass `--allow-conflicts` (or inspect JSON conflict tickets) to emit non-blocking conflict manifests for a resolver pass without halting the rest of the swarm.
- **Instant rollback:** If integration causes downstream regression, run `arks undo` to revert the entire wave atomically.

## 3. Query Graph & Provenance with `arks revset`

Query commits, mutable stacks, conflict state, and verified agent attestations using pure-Rust `arks-revset`:

```sh
arks revset 'mutable() & ~conflicts()' --json
arks revset 'agent("*") & verified()' --json
arks revset 'draft() & ~conflicts()' --json
arks revset 'ancestors(main) & author("alice")'
```

## 4. Zero-Checkout Headless Cloud Commit API

Stateless cloud runners without local clones can drive any `arks serve` repository over HTTPS RBAC Bearer tokens:
- Inspect trees/blobs: `GET /api/v1/repos/{owner}/{repo}/kinetic/tree?rev=main&path=...` and `/kinetic/blob`
- Preview merge cleanly: `POST /api/v1/repos/{owner}/{repo}/kinetic/merge-check`
- Commit with server-side rebase (`auto_rebase: true`) and provenance (`actor`, `intent`, `task_ref`): `POST /api/v1/repos/{owner}/{repo}/kinetic/commit`
- Record verification attestations: `POST /api/v1/repos/{owner}/{repo}/kinetic/attest`
