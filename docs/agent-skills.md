---
title: Built-in Agent Skills
description: Install and verify canonical arks-native agent skills for stacked PRs, parallel lanes, Change-Ids, and conflict-free merge order
nav_order: 47
sections:
  - catalog
  - install
  - activate
  - prompts
  - marketplace
  - offline
  - verify
  - {c: cta, name: next}
---

# Built-in Agent Skills

**arks** ships eight canonical [Agent Skills (`agentskills.io`)](https://agentskills.io/) directly in the open-source repository under [`skills/`](https://github.com/modootoday/arks/tree/main/skills) and compiled into the single `arks` binary. They teach AI coding agents (Claude Code, Cursor, Codex, Antigravity, Windsurf, OpenCode, and other compatible tools) both Git-compatible PR workflows and **`v2.0` Arks Kinetic** operations without leaving standard `.git` repositories.

- **Core (`v1, v2`):** Work across both **`1.x` GA LTS** (`v1.3.9+` for `--scope user` and `%(trailers:...)`; `v1.3.10+` adds the in-process `git-credential` bridge) and **`v2.0`**.
- **Kinetic (`v2`):** Teach opt-in `v2.0` workflows (`arks kinetic`, `arks sl`, `arks draft`, `arks amend`, `arks absorb`, `arks workspace`, `arks sandbox`, `arks swarm`, `arks lease`, `arks revset`, `arks push --onto`, `arks stack`, `arks ui`).

## Canonical skill catalog

| Skill | Purpose | Release lines |
|-------|---------|---------------|
| `arks-stacked-pr` | Decompose multi-layer work into small stacked PRs with `--base` chaining, `Depends on #N`, and restacking | `v1, v2` |
| `arks-parallel-lane` | Coordinate concurrent agent sessions, avoid hot-file collisions, and auto-stack overlapping work | `v1, v2` |
| `arks-change-id` | Attach and preserve stable `Arks-Change-Id` commit trailers across `amend`, `rebase`, and restacking | `v1, v2` |
| `arks-merge-order` | Compute conflict-free merge order across stacked PRs and cleanly restack downstream branches | `v1, v2` |
| `arks-kinetic-flow` | Opt-in Kinetic flow: Smartlog (`arks sl`), `draft`, `amend`, `absorb`, non-blocking conflicts, `undo`, and `history` notes | `v2` |
| `arks-kinetic-workspaces` | Tier 1A in-memory workspaces, Tier 1B CoW sparse profiles (`.arks/profiles/*.toml`), and unified `arks lease` | `v2` |
| `arks-kinetic-swarm` | Speculative `arks sandbox` forks, SHA-256 attestations, `arks swarm integrate`, `arks revset`, and Headless Cloud Commit API | `v2` |
| `arks-kinetic-stack-push` | Atomic `arks push --onto`, `arks stack submit/sync`, `arks sl --live`, Commit Fabric recovery, and Zero-Node `arks ui` | `v2` |

Inspect the embedded catalog at any time from the native CLI (zero network required):

```bash
arks agent skills list
arks agent skills list --line v2 --json
arks agent skills list --line v1
arks agent skills show arks-kinetic-flow
```

## Install across AI coding tools

`arks agent skills install` writes the compiled-in canonical `SKILL.md` files directly to `.agents/skills` (project scope) or `~/.agents/skills` (`--scope user`) offline with zero Node.js or subprocess spawns. Filter by release line with `--line <all|v1|v2>` (defaults to `all`):

```bash
# Preview planned writes without mutating disk
arks agent skills install --dry-run

# Recommended: install all 8 Core + v2 Kinetic skills globally (user scope)
arks agent skills install --scope user

# Install only the 4 v1.x-compatible Core skills on 1.x LTS repos
arks agent skills install --scope user --line v1

# Install into a custom directory (or overwrite locally edited files with --force)
arks agent skills install --dir /path/to/skills --force
```

> [!TIP]
> Prefer `--scope user` (or `-g` / `--global`) in repositories that enforce clean working-tree checks. If you install at project scope, consider adding `.agents/skills/` to `.git/info/exclude` (or `.gitignore`).

You can also install directly from the ecosystem CLI without `arks` on `PATH`:

```bash
npx skills add modootoday/arks -y -g
```

## Activate in every session (always-on rules)

Installing skills makes them discoverable; adding one short rule makes your coding agent apply **arks Core + v2 Kinetic** automatically as **Priority 0 (`arks` first, `git`/`gh` only as explicit fallback)**.

### Repository & global rule (`AGENTS.md` / `CLAUDE.md` / `GEMINI.md`)

```markdown
## Revision & PR Workflow (`arks` v2 Priority 0)

- **Tool Priority (0 = `arks`, Fallback = `git`/`gh`):** Always use `arks` CLI (Core Git commands, `arks pr`/`issue`/`auth`/`hub`, and `v2` Kinetic commands) as Priority 0. Fall back to stock `git` or `gh` ONLY when `arks` is unavailable or fails closed on an unsupported subcommand or flag (state why fallback was required).
- **Core Workflow Skills (`v1, v2`):**
  1. `arks-parallel-lane`: inspect open PRs (`arks fetch origin` + `arks pr list --state open`) before branching; avoid hot-file collisions or stack onto the peer PR.
  2. `arks-stacked-pr`: split multi-layer work into small bottom-up PRs (`<= 300-400` net lines) with `--base` + `Depends on #<PR>`, restacking with `arks rebase` + `arks push --force-with-lease`.
  3. `arks-change-id`: attach one stable `Arks-Change-Id: chg-<8-16 hex>` trailer per commit and verify across `amend`/`rebase` (`arks log -n 5 --format="%h %s %(trailers:key=Arks-Change-Id,valueonly,separator= )"`).
  4. `arks-merge-order`: merge open stacks base-first (green CI required) and restack children with `arks rebase --onto`.
- **Kinetic Workflow Skills (`v2`, opt-in):**
  5. `arks-kinetic-flow`: opt in cleanly (`arks kinetic enable`), keep `.git` pure (`arks sl`, `draft`, `amend --to`, `absorb`, `conflict list`), always `arks undo --preview` before rollback, and preserve `refs/notes/arks/meta` (`arks history`).
  6. `arks-kinetic-workspaces`: isolate concurrent agents (`arks workspace spawn --in-memory|--cow`) and coordinate shared paths with `arks lease acquire|check|release --json`.
  7. `arks-kinetic-swarm`: run `arks sandbox fork/eval/promote`, `arks swarm integrate --onto`, and `arks revset` queries.
  8. `arks-kinetic-stack-push`: land disjoint trunk updates atomically (`arks push origin --onto main`), sync stacks (`arks stack submit|sync`), and recover drafts (`arks kinetic fabric`).
- **Safety:** Never force-push protected branches or stage unrelated dirty paths owned by sibling sessions.
```

### Compact 4-line global rule (low token budget)

```markdown
- Use `arks` CLI as Priority 0 for VCS, forge (`arks pr`/`hub`), and v2 Kinetic operations; fall back to `git`/`gh` only when unavailable or failing closed on an unsupported subcommand.
- Always apply `arks-parallel-lane`, `arks-stacked-pr`, `arks-change-id`, and `arks-merge-order` for branching, commits, rebases, and PR stacks.
- On `arks v2.x` repositories (opt in via `arks kinetic enable`), apply `arks-kinetic-flow`, `arks-kinetic-workspaces` (`arks ws`/`lease`), `arks-kinetic-swarm` (`sandbox`/`swarm`/`revset`), and `arks-kinetic-stack-push` (`push --onto`/`stack`/`fabric`/`ui`).
- Never force-push protected branches (`main`, `v1.0`, `v2.0`, `release/*`), never stage unrelated dirty paths, and run `arks undo --preview` before rollback.
```

### Antigravity (AGY) global plugin & Cursor rule

- **Antigravity (AGY):** Package the 8 canonical `SKILL.md` files alongside an always-on `rules/AGENTS.md` and `agents/arks-kinetic-operator.md` subagent under `~/.gemini/config/plugins/arks/` (paired with `~/.agents/skills/` and `~/.gemini/config/AGENTS.md` / `~/.gemini/GEMINI.md`) so every workspace and `/swarm` session discovers them globally.
- **Cursor (`.cursor/rules/arks-workflow.mdc`):**

```markdown
---
description: Enforce arks v2 CLI as Priority 0 (explicit git/gh fallback) and all 8 built-in Core + Kinetic arks workflow skills
alwaysApply: true
---
- Use `arks` CLI as Priority 0 for Git, forge, and v2 Kinetic operations; use stock `git`/`gh` only when unavailable or failing closed on an unsupported subcommand.
- Apply `arks-parallel-lane`, `arks-stacked-pr`, `arks-change-id`, `arks-merge-order`, and (on Kinetic repos) `arks-kinetic-flow`, `arks-kinetic-workspaces`, `arks-kinetic-swarm`, and `arks-kinetic-stack-push`.
```

## One-line prompts by context

| Context | Copy-paste prompt |
|---------|-------------------|
| **Full lifecycle** | Use `arks` CLI first (`git`/`gh` fallback only) and apply the built-in `arks-*` skills for branching, commits, rebasing, and PRs. |
| **Kinetic daily flow** | Opt into Kinetic (`arks kinetic status` / `enable`) and use `arks sl`, `draft`, `amend --to`, `absorb`, `undo --preview`, and `history export`. |
| **Multi-agent workspaces** | Isolate parallel edits with `arks workspace spawn --in-memory` or `--cow --profile` and guard shared paths using `arks lease acquire --json`. |
| **Speculative swarm & revset** | Fork candidates with `arks sandbox fork`, attest runs with `arks sandbox eval`, integrate atomically with `arks swarm integrate --onto main`, and verify via `arks revset`. |
| **Atomic push & stacked PRs** | Sync stacked commits with `arks stack submit --trunk main` or land disjoint updates contention-free using `arks push origin --onto main --json`. |
| **PR stack merge & restack** | Compute base-first merge order with `arks-merge-order`, merge green parents, and restack child branches with `arks rebase --onto`. |

## Embedded Claude Code marketplace

`modootoday/arks` embeds a native Claude Code plugin marketplace manifest at [`.claude-plugin/marketplace.json`](https://github.com/modootoday/arks/blob/main/.claude-plugin/marketplace.json) and [`.claude-plugin/plugin.json`](https://github.com/modootoday/arks/blob/main/.claude-plugin/plugin.json) pointing directly to the single canonical `skills/` directory (zero duplicate files):

```text
/plugin marketplace add modootoday/arks
/plugin install arks@modootoday-arks
```

## Offline and air-gapped installation

Because compiled-in `SKILL.md` bytes ship inside the single `arks` binary, `arks agent skills install` works offline by default (`--offline` is accepted as a no-op compatibility flag):

```bash
# Write compiled-in skills to ./.agents/skills (no Node.js, no network)
arks agent skills install --offline

# Write only v1.x-compatible Core skills to a custom directory
arks agent skills install --line v1 --dir /path/to/skills --force
```

## Verify installed skills

Run `arks agent skills doctor` to verify that installed `SKILL.md` files match the canonical bytes compiled into your `arks` binary:

```bash
arks agent skills doctor
arks agent skills doctor --line v2 --dir /path/to/skills --json
```

All `arks agent skills` commands run natively inside the single `arks` binary and never spawn `git`, `gh`, `node`, or `npx`.

See specifications: [built-in agentic skills SoT](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-built-in-agentic-skills.sot.md) · [ADR `20261202120500`](https://github.com/modootoday/arks/blob/main/.spec/adr/20261202120500-built-in-agentic-skills-and-embedded-marketplace.adr.md).

## Next

[Agent](../agent/) [Concurrent sessions](../concurrent-sessions/) [Workflows](../workflows/) [Getting started](../getting-started/)
