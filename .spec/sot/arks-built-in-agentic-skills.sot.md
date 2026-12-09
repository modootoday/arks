---
id: sot:root/arks-built-in-agentic-skills
title: arks built-in Agent Skills and embedded marketplace
status: active
created: 2026-12-02T12:08:00Z
updated: 2026-12-08T09:00:00Z
tags: [sot, agent-skills, arks-agent, marketplace, stacked-pr, parallel-lane, kinetic, virtual-lanes, bookmark, v1, v2]
verify: manual
rel:
  depends_on:
    - research:root/20261202120000
    - research:root/20261208081500
    - adr:root/20261202120500
    - adr:root/20261208090000
    - sot:root/arks-kinetic-virtual-lanes
    - sot:root/arks-agent-product-intent
    - sot:root/arks-agent-cli-surface
    - sot:root/public-surface
    - sot:root/language-english-only
---

# arks built-in Agent Skills and embedded marketplace

Version **0.4.0**. Normative specification for product-shipped Agent Skills, the embedded multi-CLI marketplace/plugin bundle inside `modootoday/arks`, and the offline `arks agent skills` CLI surface across **`v1.0`** (`1.x` LTS Core) and **`v2.0`** (`2.x` Core + Kinetic, targeting plugin bundle `2.2.0` with Virtual Lanes, Bookmark Unification, and `--share-cache`).

## 1. Single Canonical Source (Normative)

1. All product-shipped Agent Skills MUST reside exclusively at `<repo-root>/skills/<skill-name>/SKILL.md`.
2. Each skill MUST conform to the [Agent Skills Specification](https://agentskills.io/specification):
   - YAML frontmatter with required `name` (lowercase alphanumeric + single hyphens, matching parent folder) and `description` (`<= 1024` chars, stating both capability and trigger conditions).
   - Optional `license: MIT OR Apache-2.0` and `metadata` (`author: modootoday`, `arks-lines: "v1,v2"` or `"v2"`).
   - Markdown body `< 500` lines, strictly English-only (zero Hangul per [[sot:root/language-english-only]]), and strictly open-core (zero private hosted SaaS URLs, billing tiers, or proprietary lock-in per [[sot:root/public-surface]]).
3. Internal repository-development skills remain under `.agents/skills/` and MUST NOT be mixed into `skills/` or embedded into the `arks` binary.
4. No second copy of any shipped `SKILL.md` may exist anywhere in the repository. Both `.claude-plugin/` and `crates/arks-agent` MUST reference `skills/` directly (relative path / compile-time `include_str!`).

## 2. Canonical Built-In Skill Set (8 Skills: 4 Core + 4 v2 Kinetic)

The four Core skills (`arks-lines: "v1,v2"`) work out of the box on **`arks v1.x`** and **`arks v2.x`** using Git-compatible commands (`arks`, `arks hub`) with optional **`v2.x` Kinetic** sections. The four Kinetic skills (`arks-lines: "v2"`) teach **`arks v2.0`** Kinetic workflows while keeping standard `.git` purity:

| Skill Directory | Lines | Purpose & Behavioral Contract |
|---|---|---|
| `skills/stacked-pr/SKILL.md` | `v1,v2` | Decompose multi-layer work into small stacked PRs (`Spec/Model -> Core/API -> UI/Test`), chain branch bases (`--base <parent-branch>`), record `Depends on #<pr>`, restack downstream branches (`arks rebase --onto` + `arks push --force-with-lease`), and (for `2.2.0` on `v2`) leverage `arks bookmark` + `arks lane commit` stack workflows. |
| `skills/parallel-lane/SKILL.md` | `v1,v2` | Inspect open PRs before branching, avoid shared hot-file collisions (`Cargo.toml`, `package.json`, lockfiles, routers), convert colliding parallel work into stacked PRs, and (for `2.2.0` on `v2`) choose single-directory `arks lane` + `arks lease acquire --lane` for disjoint same-checkout tasks vs `arks ws spawn --cow` for isolated builds. |
| `skills/change-id/SKILL.md` | `v1,v2` | Attach and preserve stable `Arks-Change-Id` commit trailers across `commit --amend`, `rebase`, and stack restacking so revision evolution stays traceable across force-pushes. |
| `skills/merge-order/SKILL.md` | `v1,v2` | Inspect open PR stacks, `Depends on #N` chains, and overlapping files to compute a conflict-free base-first merge order and restack downstream child branches. |
| `skills/kinetic-flow/SKILL.md` | `v2` | Guides opt-in `arks kinetic enable`/`disable`, Smartlog (`arks sl`), `arks draft`, `arks amend --to`, `arks absorb`, `arks split`/`fold`/`compose`/`converge`, single-path `arks lane` (`create\|list\|status\|apply\|unapply\|assign\|commit\|absorb\|push`), `ChangeUid`-tracked `arks bookmark` (`create\|move\|rename\|delete\|track\|list`), non-blocking `arks conflict list\|inspect`, lock-free `arks undo --preview`/`arks op log\|restore`, portable `arks history status\|export\|import\|sync`, and guarded auto-snapshot gates. |
| `skills/kinetic-workspaces/SKILL.md` | `v2` | Guides multi-agent isolation using single-path `arks lane` vs Tier 1A zero-disk `--in-memory` workspaces (`arks workspace spawn\|exec\|list\|remove`), Tier 1B `--cow --profile` sparse profiles with opt-in `--share-cache` (`.arks/profiles/*.toml`), unified `arks worktree` / `arks ws` registration, `arks workspace scan`, and unified `arks lease acquire\|check\|release\|list --json` (`--lane`). |
| `skills/kinetic-swarm/SKILL.md` | `v2` | Guides speculative candidate exploration (`arks sandbox fork\|write\|commit\|eval\|promote\|discard`), SHA-256 verification attestations, atomic `arks swarm integrate --onto` + `arks undo`, `arks revset` queries, and zero-checkout Headless Cloud Commit API workflows. |
| `skills/kinetic-stack-push/SKILL.md` | `v2` | Guides contention-free trunk integration via server-side `arks push origin --onto main`, stacked PR lifecycle (`arks stack submit\|sync\|status`, `arks sl --live`), Commit Fabric draft recovery (`arks kinetic fabric sync\|list\|recover`), and Zero-Node Graph UI (`arks ui --check --json`, distinct from terminal `arks gui`). |

## 3. Embedded Marketplace & Runtime-Neutral Plugin Bundle (Normative)

1. `modootoday/arks` MUST ship the runtime-neutral default plugin bundle and **6 JSON manifests** at repository root / `.claude-plugin/` (per-runtime hook files move out to optional `contrib/runtime-hooks/` per #835/#836):
   - `plugin.json` (Antigravity / universal plugin manifest, carrying `version`, `suggestedPrompts`, `logo`)
   - `mcp.json` and `mcp_config.json` (read-only `arks mcp serve --stdio --read-only` MCP server descriptors)
   - `gemini-extension.json` (Gemini CLI extension manifest, version-locked to `plugin.json`)
   - `.claude-plugin/plugin.json` (`name: "arks"`, `skills: "./skills"`, version-locked to `plugin.json`, without a `"hooks"` entry)
   - `.claude-plugin/marketplace.json` (`name: "modootoday-arks"`, `owner: { "name": "modootoday" }`, `plugins: [{ "name": "arks", "source": "./", "strict": true, "description": "..." }]`)
   - Shared always-on bundle assets: neutral opt-in `rules/AGENTS.md` (covering `.agents/skills`, opt-in Kinetic workflows, and `.arks/policy.toml` / `arks policy check`) and `agents/arks-kinetic-operator.md`. Per-runtime hooks (`antigravity/hooks.json`, `claude-code/hooks.json`, `gemini-cli/hooks.json` using `BeforeTool`/`AfterTool`, and `scripts/arks-gap-hook.mjs`) live exclusively in optional `contrib/runtime-hooks/`.
2. **Version `2.2.0` Lockstep Co-Evolution:** When Kinetic Virtual Lanes, Bookmark Unification, and `--share-cache` ship on `v2.0` per [[sot:root/arks-kinetic-virtual-lanes]] and [[plan:root/20261208090500]] Phase VL6, all 4 impacted skills (`parallel-lane`, `stacked-pr`, `kinetic-flow`, `kinetic-workspaces`), `rules/AGENTS.md`, `agents/arks-kinetic-operator.md`, all 7 JSON manifests (`version: "2.2.0"` + updated `suggestedPrompts`), `crates/arks-agent/src/skills.rs` (`BUILTIN_SKILLS`), and `docs/` MUST update in lockstep.
3. Users of Claude Code install directly from `modootoday/arks`:
   - `claude plugin marketplace add modootoday/arks`
   - `claude plugin install arks@modootoday-arks`
4. Users of multi-agent CLIs (`skills.sh` / `vercel-labs/skills`, Antigravity `agy`, Gemini CLI, Cursor, Codex, OpenCode) install directly from `modootoday/arks`:
   - `npx skills add modootoday/arks`
5. Packaging overlays (`packaging/npm`, `packaging/pypi`) MAY include `skills/` passively for package-level skill discovery without adding any runtime dependency on `pmcp` or Node.js.

## 4. CLI Surface: `arks agent skills` (Normative)

Extends [[sot:root/arks-agent-cli-surface]] inside the single `arks` binary (internal crate `arks-agent`; never spawns `git`, `gh`, `node`, or `npx`):

| Subcommand | Behavior |
|---|---|
| `arks agent skills list [--line <all\|v1\|v2>] [--json]` | Lists compiled-in skills matching `--line` (default `all`) with `name`, `description`, and supported `v1`/`v2` lines. |
| `arks agent skills show <name>` | Prints the canonical `SKILL.md` body of `<name>` to stdout (pipe-friendly for any custom agent or prompt). |
| `arks agent skills install [OPTIONS]` | By default installs matching built-in `SKILL.md` bytes offline directly into `.agents/skills` (`--scope project`), `~/.agents/skills` (`--scope user` / `-g`), or `--dir <path>` with zero Node.js, `npx`, or network dependency. Fails closed (exit code 2) on `--agent <name>` with a manual `npx` command hint. |
| `arks agent skills doctor [--line <all\|v1\|v2>] [--scope project\|user] [--dir <path>] [--json]` | Audits installed skill files in `.agents/skills` (or `--dir <path>`) against compiled-in canonical bytes and reports `clean`, `missing`, or `outdated`. |

### `install` & Filter Options

- `--line <all|v1|v2>`: filters skills to `all` (default), `v1` (skills supporting `v1`), or `v2` (skills supporting `v2`); unknown `--line` values fail closed with exit code 2.
- Default (offline): writes compiled-in `SKILL.md` files directly to `.agents/skills` (`--scope project`, default) or `~/.agents/skills` (`--scope user` / `-g` / `--global`) with zero subprocess spawns.
- `--offline` (also `-y` / `--yes`): accepted as idempotent compatibility flags (offline write is always the default).
- `--skill <name>`: selects specific built-in skill(s) (repeatable; overrides `--line` when specified).
- `--dir <path>`: explicit destination directory override.
- `--agent <name>` (also `-a <name>`): unsupported in the built-in offline installer; fails closed with exit code 2 and prints the equivalent manual `npx --yes skills add modootoday/arks ...` command for external execution.
- `--dry-run`: prints the planned file writes without mutating disk.
- `--force`: overwrites locally modified `SKILL.md` files (default refuses to clobber unmatching local edits and exits 1).

## 5. Dual-Line Shipping & Verification Gates

1. `main` and `v2.0` ship the full 8-skill suite (Core + Kinetic); `v1.0` keeps only the 4 `v1,v2` Core skills (Kinetic-free LTS).
2. Required automated verification before Claimed:
   - Rust unit tests in `crates/arks-agent/src/skills.rs`: frontmatter parser validation (`agentskills.io` / YAML 1.2 constraints), byte-equality check between embedded strings (`BUILTIN_SKILLS`) and `<repo-root>/skills/*/SKILL.md`, offline `install`/`doctor`/`--line`/`--dry-run`/`--force` across temp project & home directories, 6-manifest runtime-neutral default schema/path/version-lock validation (`plugin.json`, `mcp.json`, `mcp_config.json`, `gemini-extension.json`, `.claude-plugin/plugin.json` without `"hooks"`, `.claude-plugin/marketplace.json`), plus `contrib/runtime-hooks/` per-runtime hook event-name validation (`BeforeTool`/`AfterTool` for Gemini CLI, `PreToolUse`/`PostToolUse` for Antigravity and Claude Code).
   - Multi-CLI validation gates for `2.2.0`: `claude plugin validate --strict .`, `agy plugin validate --strict`, and `gemini extensions validate` (plus JSON schema checks for Cursor/Codex/OpenCode MCP discovery).
   - Zero forbidden `git`/`gh`/`node`/`npx` subprocess spawns in `arks-agent`.
   - `spec check` clean (`0` errors, `0` warnings).
