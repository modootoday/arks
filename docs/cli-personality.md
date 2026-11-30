---
title: CLI personality
description: Single binary arks — git, gh, and arks personalities
nav_order: 35
interactive_widget: cli-explorer
sections:
  - {name: what, visual: cli-explorer}
  - resolve
  - overlap
  - honesty
  - {c: cta, name: next}
---

# CLI personality

The published binary is **`arks` only**. Drop-in for stock tools is **personality dispatch** — not a second crates.io binary named `git` or `gh`.

## Personalities

| Personality | When | Behavior |
|-------------|------|----------|
| **git** | `alias git=arks`, basename `git`, or `ARKS_PERSONALITY=git` | Peer-pure Git argv, stdout shape, and exit-code semantics |
| **gh** | `alias gh=arks`, basename `gh`, or `ARKS_PERSONALITY=gh` | Peer-pure forge-client argv, stdout, and exit codes |
| **arks** (default) | Bare `arks` | **Git-first** merged surface: porcelain + flat forge leaves; unified overlap output/exit where designed |

Resolution order (first wins): explicit `ARKS_PERSONALITY` → argv0 / shim basename → default `arks`.

## What each personality owns

- **git** — Pure Git behavior only. No forge output or Kinetic verbs; classic `lease`, `status`, and `config` stay Git-compatible.
- **gh** — Surveyed `gh` command grammar only. No Git or Kinetic verbs unless `gh` already owns that command.
- **arks** — **Two-Tier Hybrid CLI** backed by `CommandLayer` and `CommandFactory`:
  - **Classic Git & flat forge commands** (`pr`, `issue`, `auth`, `release`). Nested `arks hub …` stays as a transitional alias.
  - **Kinetic umbrella (`arks kinetic <cmd>`):** Owns `enable`, `status`, `gc-journal`, `compose`, `converge`, and `fabric`. It also forwards every flat Kinetic verb (`sl`, `draft`, `amend`, `absorb`, `undo`, `workspace`/`ws`, `sandbox`, `swarm`, `lease`). Run `arks kinetic --help` to see the full map.
  - **Flat daily shortcuts:** Everyday commands (`sl`, `draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `undo`, `redo`, `op`, `conflict`, `revset`, `stack`, `ui`) and agent verbs (`workspace`/`ws`, `sandbox`, `swarm`, `lease`) sit flat beside Git.
  - **Machine discovery:** `arks help --json` prints a structured, personality-filtered command and flag catalog directly from the live registry.
  - **Clear binary roles:** `arks serve` hosts HTTP/SSH/LFS/forge, `arks daemon` runs `git://`, `arks ui` opens the Zero-Node browser graph (distinct from `arks gui`), and `arks agent` runs optional LLM review.

Scripts and CI calling `git` or `gh` should keep peer personalities for strict stdout and exit codes. Use bare `arks` for merged output or opt-in Arks Kinetic ([Arks Kinetic](../kinetic/)).

## Overlap leaves (`status`, `config`, `repo`, …)

Under personality **arks**:

1. **Parse** Git grammar first; fall through to forge grammar if not a valid/applicable Git form.
2. **Output** a unified Git + Forge view by default (not “pick one peer only”).
3. **Exit** fail-closed: non-zero if either enabled layer fails (unless single-peer flags isolate one peer).

Hard-renames such as `inbox` / `forge-config` are **demoted optional aliases** only — not the taught primary nouns.

## Honesty

Clean-room Docker tests verify personality dispatch, the `CommandFactory` registry, named exit tables, the Two-Tier Hybrid CLI (`65/65` help cases, `arks help --json`, unified `lease`, read-only opt-in safety), and strict `git`/`gh` isolation (`0` regressions on the 1:1 stock-Git oracle). Receipts: [zero-partial](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json) · [Kinetic isolation](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164000-v200-g43-kinetic-ux-and-personality/receipt.json) · [CLI UX & factory](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130034205-v200-cli-ux-governance/receipt.json). Product paths never spawn `git` or `gh`.

Maintainer specifications: [personality factory](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-cli-personality-factory.sot.md), [output/exit contract](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-cli-output-exit-contract.sot.md), and [Kinetic architecture](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md).

## Next

[Arks Kinetic](../kinetic/) [Alias git → arks](../alias-git-arks/) [Completeness](../completion/) [Forge client](../arks-hub/)
