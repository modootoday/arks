---
id: sot:root/arks-built-in-agentic-skills
title: arks built-in Agent Skills and embedded marketplace
status: active
created: 2026-12-02T12:08:00Z
updated: 2026-12-02T12:08:00Z
tags: [sot, agent-skills, arks-agent, marketplace, stacked-pr, parallel-lane, v1, v2]
verify: manual
rel:
  depends_on:
    - research:root/20261202120000
    - adr:root/20261202120500
    - sot:root/arks-agent-product-intent
    - sot:root/arks-agent-cli-surface
    - sot:root/public-surface
    - sot:root/language-english-only
    - sot:root/multi-line-maintenance-and-session-topology
---

# arks built-in Agent Skills and embedded marketplace

Version **0.1.0**. Normative specification for product-shipped Agent Skills, the embedded marketplace manifest inside `modootoday/arks`, and the offline `arks agent skills` CLI surface shared across **`v1.0`** and **`v2.0`**.

## 1. Single Canonical Source (Normative)

1. All product-shipped Agent Skills MUST reside exclusively at `<repo-root>/skills/<skill-name>/SKILL.md`.
2. Each skill MUST conform to the [Agent Skills Specification](https://agentskills.io/specification):
   - YAML frontmatter with required `name` (lowercase alphanumeric + single hyphens, matching parent folder) and `description` (`<= 1024` chars, stating both capability and trigger conditions).
   - Optional `license: MIT OR Apache-2.0` and `metadata` (`author: modootoday`, `arks-lines: "v1,v2"`).
   - Markdown body `< 500` lines, strictly English-only (zero Hangul per [[sot:root/language-english-only]]), and strictly open-core (zero private hosted SaaS URLs, billing tiers, or proprietary lock-in per [[sot:root/public-surface]]).
3. Internal repository-development skills remain under `.agents/skills/` and MUST NOT be mixed into `skills/` or embedded into the `arks` binary.
4. No second copy of any shipped `SKILL.md` may exist anywhere in the repository. Both `.claude-plugin/` and `crates/arks-agent` MUST reference `skills/` directly (relative path / compile-time `include_str!`).

## 2. Core Built-In Skill Set (v1 + v2 Common)

Every shipped skill MUST work out of the box on **`arks v1.x`** using Git-compatible commands (`arks`, `arks hub`) and include an optional **`v2.x` Kinetic** section where `v2.x` provides higher-level ergonomics:

| Skill Directory | Purpose & Behavioral Contract |
|---|---|
| `skills/arks-stacked-pr/SKILL.md` | Guides agents to decompose multi-layer work into small stacked PRs (`Spec/Model -> Core/API -> UI/Test`), chain branch bases (`--base <parent-branch>`), record explicit `Depends on #<pr>` trailers in PR bodies, and restack downstream branches (`arks rebase --onto` + `arks push --force-with-lease`) after upstream merges. |
| `skills/arks-parallel-lane/SKILL.md` | Guides multi-session agents to claim disjoint file/lane scopes before editing, avoid shared hot-file collisions (`Cargo.toml`, `package.json`, lockfiles, routers), and automatically switch from a colliding parallel branch into a stacked PR on top of the active peer branch. |
| `skills/arks-change-id/SKILL.md` | Guides agents to attach and preserve stable `Arks-Change-Id` commit trailers across `commit --amend`, `rebase`, and stack restacking so revision evolution remains traceable across force-pushes. |
| `skills/arks-merge-order/SKILL.md` | Guides agents to inspect open PR stacks, `Depends on #N` chains, and overlapping modified files to compute a conflict-free merge sequence and cleanly restack/retire merged parent branches. |

## 3. Embedded Marketplace Manifest (Normative)

1. `modootoday/arks` MUST ship `.claude-plugin/plugin.json` and `.claude-plugin/marketplace.json` at repository root:
   - `.claude-plugin/plugin.json`: `name: "arks"`, `description`, `version`, `skills: "./skills"`.
   - `.claude-plugin/marketplace.json`: `name: "modootoday-arks"`, `owner: { "name": "modootoday" }`, `plugins: [{ "name": "arks", "source": "./", "description": "..." }]`.
2. Users of Claude Code install directly from `modootoday/arks`:
   - `claude plugin marketplace add modootoday/arks`
   - `claude plugin install arks@modootoday-arks`
3. Users of multi-agent CLIs (`skills.sh` / `vercel-labs/skills`) install directly from `modootoday/arks`:
   - `npx skills add modootoday/arks`
4. Packaging overlays (`packaging/npm`, `packaging/pypi`) MAY include `skills/` passively for package-level skill discovery without adding any runtime dependency on `pmcp` or Node.js.

## 4. Offline CLI Surface: `arks agent skills` (Normative)

Extends [[sot:root/arks-agent-cli-surface]] inside the single `arks` binary (internal crate `arks-agent`, zero external `git`/`gh`/`node` subprocesses):

| Subcommand | Behavior |
|---|---|
| `arks agent skills list [--json]` | Lists all compiled-in skills with `name`, `description`, and supported `v1`/`v2` lines. |
| `arks agent skills show <name>` | Prints the canonical `SKILL.md` body of `<name>` to stdout (pipe-friendly for any custom agent or prompt). |
| `arks agent skills install [OPTIONS]` | Writes canonical skill directories to the selected agent target(s) offline from compiled-in bytes. |
| `arks agent skills doctor [--scope project\|user]` | Audits installed skill directories against the compiled-in canonical SHA-256 digest and reports missing, outdated, or clean status. |

### `install` Options & Target Mapping

- `--agent <target>`: `auto` (default), `agents`, `claude`, `cursor`, `codex`, `copilot`, `gemini`, `windsurf`, `all`.
- `--scope <scope>`: `project` (default, relative to repo root / CWD) or `user` (relative to `$HOME`).
- `--skill <name>`: repeatable; installs all built-in skills if omitted.
- `--dir <path>`: explicit destination directory override (mutually exclusive with `--agent`).
- `--dry-run`: prints planned file operations without writing.
- `--force`: overwrites locally modified `SKILL.md` files (default refuses to clobber unmatching local edits).

Canonical target path map:

| `--agent` | `--scope project` | `--scope user` |
|---|---|---|
| `agents` (cross-agent open standard) | `.agents/skills` | `~/.agents/skills` |
| `claude` | `.claude/skills` | `~/.claude/skills` |
| `cursor` | `.cursor/skills` | `~/.cursor/skills` |
| `codex` | `.codex/skills` | `~/.codex/skills` |
| `copilot` | `.github/skills` | `~/.copilot/skills` |
| `gemini` | `.gemini/skills` | `~/.gemini/skills` |
| `windsurf` | `.windsurf/skills` | `~/.codeium/windsurf/skills` |
| `auto` | Detects existing agent dot-directories in workspace; defaults to `.agents/skills` when none exist | Detects existing agent dot-directories in `$HOME`; defaults to `~/.agents/skills` |

## 5. Dual-Line Shipping & Verification Gates

1. This specification applies to **`main`**, **`v1.0`** (`port/v1.0`), and **`v2.0`** (`port/v2.0`).
2. Required automated verification before Claimed:
   - Rust unit tests in `arks-agent`: frontmatter parser validation (`agentskills.io` constraints), byte-equality check between embedded strings and `<repo-root>/skills/*/SKILL.md`, offline `install`/`doctor`/`--dry-run`/`--force` across temp project & home directories, and `.claude-plugin/*.json` schema/path validation.
   - Zero forbidden `git`/`gh`/`node` subprocess spawns in `arks-agent`.
   - `spec check` clean (`0` errors, `0` warnings).
