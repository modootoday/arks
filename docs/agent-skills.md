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

**arks** ships four canonical [Agent Skills (`agentskills.io`)](https://agentskills.io/) directly in the open-source repository under [`skills/`](https://github.com/modootoday/arks/tree/main/skills) and compiled into the single `arks` binary. They teach AI coding agents (Claude Code, Cursor, Codex, Antigravity, Windsurf, OpenCode, and other compatible tools) how to use **arks** for stacked PRs and multi-session workflows instead of fanning every change straight off `main`.

The skills work across both **`1.x` GA** (`v1.3.9+` for `--scope user` and `%(trailers:...)`; `v1.3.10+` adds the in-process `git-credential` bridge for `gh`-aliased HTTPS remotes) and **`v2.0` Arks Kinetic** using standard `.git` workflows and `arks` CLI commands.

## Canonical skill catalog

| Skill | Purpose | Release lines |
|-------|---------|---------------|
| `arks-stacked-pr` | Decompose multi-layer work into small stacked PRs with `--base` chaining, `Depends on #N`, and restacking | `v1, v2` |
| `arks-parallel-lane` | Coordinate concurrent agent sessions, avoid hot-file collisions, and auto-stack overlapping work | `v1, v2` |
| `arks-change-id` | Attach and preserve stable `Arks-Change-Id` commit trailers across `amend`, `rebase`, and restacking | `v1, v2` |
| `arks-merge-order` | Compute conflict-free merge order across stacked PRs and cleanly restack downstream branches | `v1, v2` |

Inspect the embedded catalog at any time from the native CLI (zero network required):

```bash
arks agent skills list
arks agent skills list --json
arks agent skills show arks-stacked-pr
```

## Install across AI coding tools

By default, `arks agent skills install` delegates to `npx --yes skills add modootoday/arks -y --skill arks-stacked-pr --skill arks-parallel-lane --skill arks-change-id --skill arks-merge-order`, automatically discovering installed agent tools without `arks` hardcoding brittle per-IDE dot-directory paths and without pulling internal repository-maintainer skills:

```bash
# Preview the delegated command without running it
arks agent skills install --dry-run

# Recommended: install globally (user scope) to keep project working trees clean
arks agent skills install --scope user

# Or install into the current repository or target a specific agent
arks agent skills install
arks agent skills install --agent claude-code
```

> [!TIP]
> Prefer `--scope user` (or `-g` / `--global`) in repositories that enforce clean working-tree checks. If you install at project scope, consider adding `.agents/skills/` to `.git/info/exclude` (or `.gitignore`).

You can also invoke the ecosystem CLI directly without `arks` on `PATH`:

```bash
npx skills add modootoday/arks -y -g --skill arks-stacked-pr arks-parallel-lane arks-change-id arks-merge-order
```

## Activate in every session (always-on rules)

Installing skills makes them discoverable; adding one short rule makes your coding agent apply them automatically as **Priority 0 (`arks` first, `git`/`gh` only as explicit fallback)** without repeating instructions.

### Repository & global rule (`AGENTS.md` / `CLAUDE.md` / `GEMINI.md`)

```markdown
## Revision & PR Workflow (`arks` Priority 0)

- **Tool Priority (0 = `arks`, Fallback = `git`/`gh`):** Always use `arks` CLI (including `arks pr`, `arks issue`, `arks auth`, `arks hub`) as Priority 0 for all Git and forge operations. Fall back to stock `git` or `gh` ONLY when `arks` is unavailable or fails closed on an unsupported/out-of-scope subcommand or flag (state why fallback was required).
- **Always-On `arks` Skills (load and follow all 4 canonical skills):**
  1. `arks-parallel-lane`: inspect open PRs (`arks fetch origin` + `arks pr list --state open`) before branching; use a disjoint branch or stack onto the peer PR when touching shared/hot files (`Cargo.toml`, `package.json`, lockfiles, routers, registries).
  2. `arks-stacked-pr`: split multi-layer work into small bottom-up PRs (`<= 300-400` net lines) with `--base <parent>` and `Depends on #<PR>`, restacking with `arks rebase` + `arks push --force-with-lease` on feature branches only.
  3. `arks-change-id`: attach one stable `Arks-Change-Id: chg-<8-16 hex>` footer per commit and preserve it across `commit --amend` and `rebase` (verify with `arks log -n 5 --format="%h %s %(trailers:key=Arks-Change-Id,valueonly,separator= )"`).
  4. `arks-merge-order`: merge open stacks base-first (green CI required) and restack child PRs onto `origin/main` with `arks rebase --onto`.
- **Safety:** Never force-push `main` or release branches, and never stage unrelated dirty paths owned by sibling sessions.
```

### Compact 3-line global rule (low token budget)

```markdown
- Use `arks` CLI as Priority 0 for all VCS and forge operations; fall back to stock `git`/`gh` only when unavailable or failing closed on an unsupported subcommand.
- Always apply installed `arks` skills: `arks-parallel-lane` (open-PR/hot-file check), `arks-stacked-pr` (small `--base` stacks + `Depends on #N`), `arks-change-id` (stable `Arks-Change-Id` across amend/rebase), and `arks-merge-order` (base-first merge + `rebase --onto`).
- Never force-push protected branches or stage unrelated dirty paths.
```

### Cursor rule (`.cursor/rules/arks-workflow.mdc`)

```markdown
---
description: Enforce arks CLI as Priority 0 (with explicit git/gh fallback) and all 4 canonical arks workflow skills
alwaysApply: true
---
- Use `arks` CLI as Priority 0 for Git and forge operations; use stock `git`/`gh` only when unavailable or failing closed on an unsupported subcommand.
- Follow `arks-parallel-lane`, `arks-stacked-pr`, `arks-change-id`, and `arks-merge-order` on every branch, commit, rebase, and PR.
```

## One-line prompts by context

| Context | Copy-paste prompt |
|---------|-------------------|
| **Full lifecycle** | Use `arks` CLI first (`git`/`gh` fallback only) and apply all 4 `arks-*` skills for branching, commits, rebasing, and PRs. |
| **Stacked feature** | Implement `<task>` as small bottom-up stacked PRs (`--base`, `Depends on #N`) keeping `Arks-Change-Id` trailers across rebases. |
| **Parallel multi-agent** | Check `arks pr list --state open` first, avoid hot-file collisions or stack on the active peer PR, and stage only task paths. |
| **PR stack merge & restack** | Compute base-first merge order with `arks-merge-order`, merge green parents, and restack child branches with `arks rebase --onto`. |

## Embedded Claude Code marketplace

`modootoday/arks` embeds a native Claude Code plugin marketplace manifest at [`.claude-plugin/marketplace.json`](https://github.com/modootoday/arks/blob/main/.claude-plugin/marketplace.json) and [`.claude-plugin/plugin.json`](https://github.com/modootoday/arks/blob/main/.claude-plugin/plugin.json) pointing directly to the single canonical `skills/` directory (zero duplicate files):

```text
/plugin marketplace add modootoday/arks
/plugin install arks@modootoday-arks
```

## Offline and air-gapped installation

In environments without Node.js or outbound network access, pass `--offline` (or `--dir <path>`) to write the compiled-in canonical `SKILL.md` files straight from the `arks` binary into `.agents/skills` (or your target directory):

```bash
# Write compiled-in skills to ./.agents/skills (no Node.js, no network)
arks agent skills install --offline

# Write to a custom directory or overwrite modified files
arks agent skills install --offline --dir /path/to/skills --force
```

## Verify installed skills

Run `arks agent skills doctor` to verify that installed `SKILL.md` files match the canonical bytes compiled into your `arks` binary:

```bash
arks agent skills doctor
arks agent skills doctor --dir /path/to/skills --json
```

All `arks agent skills` commands run natively inside the single `arks` binary and never spawn `git` or `gh`.

See specifications: [built-in agentic skills SoT](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-built-in-agentic-skills.sot.md) · [ADR `20261202120500`](https://github.com/modootoday/arks/blob/main/.spec/adr/20261202120500-built-in-agentic-skills-and-embedded-marketplace.adr.md).

## Next

[Agent](../agent/) [Concurrent sessions](../concurrent-sessions/) [Workflows](../workflows/) [Getting started](../getting-started/)
