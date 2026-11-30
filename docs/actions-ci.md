---
title: Actions & local CI
description: Forge Actions CLI (workflow, run, cache, variable, secret with pure-Rust NaCl encryption) and opt-in local async runner in arks serve
nav_order: 48
sections:
  - cli
  - local-runner
  - arks-symmetry
  - honesty
  - {c: cta, name: next}
---

# Actions & local CI

`arks` provides both a **native Actions CLI** for managing workflows, runs, caches, variables, and encrypted secrets, and an **opt-in local async CI runner** built into `arks serve`.

## Actions CLI (`workflow`, `run`, `cache`, `variable`, `secret`)

Works against GitHub-compatible REST v3 APIs and self-hosted `arks serve` instances without spawning `gh`:

```bash
# Inspect workflows and trigger runs:
arks workflow list
arks workflow run ci.yml
arks run list
arks run view 12345
arks run download 12345

# Manage repository caches, variables, and encrypted secrets:
arks cache list
arks variable list
arks secret set DEPLOY_KEY --body "..."
```

- **Pure-Rust secret encryption:** `arks secret set` encrypts values client-side using pure-Rust NaCl/libsodium `crypto_box_seal` against the host's public key before transmission.
- **Safe artifact extraction:** `arks run download` validates archive paths against zip-slip traversal before writing to disk.

## Local async CI runner (`arks serve`)

For air-gapped or self-hosted repositories, `arks serve` includes an opt-in local runner that executes workflows defined under `.arks/workflows/*.yml`:

```bash
arks serve --root /srv/arks/repos --allow-local-actions
```

- **Auto-trigger & lifecycle:** Triggers on push or manual dispatch with configurable timeouts, cancel, and rerun actions.
- **Live logs & artifacts:** Streams live run logs via HTMX in the Web UI, stores build artifacts, and exposes `GET /repos/{owner}/{repo}/actions/runs`.
- **Secrets redaction:** Repository secrets managed under `/settings/secrets` are automatically redacted from run logs.

## Tracked `.arks/` ↔ `.github/` symmetry

Repository-tracked declarative files under `<worktree>/.arks/` mirror `<worktree>/.github/` 1:1. Every lookup in `arks serve`, `arks hub`, and the CLI resolves in deterministic priority order: **`.arks/<path>` → `.github/<path>` → repository root**, so existing GitHub repositories work with zero changes.

| Standard `.github/` path | Symmetric `.arks/` path | Purpose |
|---|---|---|
| `.github/workflows/*.{yml,yaml}` | `.arks/workflows/*.{yml,yaml}` | CI/CD workflow definitions |
| `.github/actions/<name>/action.{yml,yaml}` | `.arks/actions/<name>/action.{yml,yaml}` | Reusable composite actions |
| `.github/ISSUE_TEMPLATE/{*.md,*.yml,config.yml}` | `.arks/ISSUE_TEMPLATE/{*.md,*.yml,config.yml}` | Issue templates (`arks serve` & `arks issue`) |
| `.github/PULL_REQUEST_TEMPLATE.md` (+ `PULL_REQUEST_TEMPLATE/*.md`) | `.arks/PULL_REQUEST_TEMPLATE.md` (+ `PULL_REQUEST_TEMPLATE/*.md`) | Pull request templates |
| `.github/CODEOWNERS`, `SECURITY.md`, `CONTRIBUTING.md`, `FUNDING.yml` | `.arks/CODEOWNERS`, `SECURITY.md`, `CONTRIBUTING.md`, `FUNDING.yml` | Ownership & community health files |
| *(arks-native extension)* | `.arks/profiles/<name>.toml`, `.arks/resolvers.toml` | Sparse checkout profiles & deterministic conflict resolvers |

**Strict tracked vs untracked boundary:** `<worktree>/.arks/` holds Git-tracked declarative files only (never locks, tokens, caches, or secrets). All untracked runtime state lives under `.git/arks/` ([Storage & LFS](../storage-and-lfs/)).

## Honesty

The Actions CLI (including NaCl sealed-box encryption and zip-slip-safe extraction) and the self-hosted `arks serve` async Actions runner/API are verified in the Docker clean-room suite. Live calls against external third-party GitHub Actions endpoints remain secrets-gated. See [Completeness](../completion/).

## Next

[Forge Web UI](../forge-web-ui/) [REST API reference](../rest-api/) [Forge client](../arks-hub/) [Operations & deploy](../operations/)
