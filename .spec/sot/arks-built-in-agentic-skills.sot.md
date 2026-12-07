---
id: sot:root/arks-built-in-agentic-skills
title: arks built-in Agent Skills and embedded marketplace
status: active
created: 2026-12-02T12:08:00Z
updated: 2026-12-08T00:00:00Z
tags: [sot, agent-skills, arks-agent, marketplace, plugin-standard, stacked-pr, parallel-lane, kinetic, v1, v2]
verify: manual
rel:
  depends_on:
    - research:root/20261202120000
    - adr:root/20261202120500
    - sot:root/arks-agent-product-intent
    - sot:root/arks-agent-cli-surface
    - sot:root/structural-conventions
    - sot:root/public-surface
    - sot:root/language-english-only
---

# arks built-in Agent Skills and embedded marketplace

Version **0.4.0**. Normative specification for product-shipped Agent Skills, the single-source multi-ecosystem plugin manifests inside `modootoday/arks`, and the offline `arks agent skills` CLI surface across **`v1.0`** (`1.x` LTS Core) and **`v2.0`** (`2.x` Core + Kinetic).

## 1. Single Canonical Source (Normative)

1. All product-shipped Agent Skills MUST reside exclusively at `<repo-root>/skills/<skill-name>/SKILL.md`.
2. Each skill MUST conform to the [Agent Skills Specification](https://agentskills.io/specification):
   - YAML frontmatter with required `name` (lowercase alphanumeric + single hyphens, matching parent folder) and `description` (`<= 1024` chars, stating both capability and trigger conditions).
   - **YAML frontmatter quoting:** `description` MUST be safely quoted (`"..."` or `>-`) so `#PR`, `#N`, or `#` tokens never trigger YAML comment truncation.
   - Optional `license: MIT OR Apache-2.0` and `metadata` (`author: modootoday`, `arks-lines: "v1,v2"` or `"v2"`).
   - Markdown body `< 500` lines, strictly English-only (zero Hangul per [[sot:root/language-english-only]]), and strictly open-core (zero private hosted SaaS URLs, billing tiers, or proprietary lock-in per [[sot:root/public-surface]]).
   - Core skills MUST use canonical `arks pr ...` (noting `arks hub pr` as alias) and `arks config ...` (no `git config` in skill examples).
3. **Internal skill boundary:** Repo-maintainer skills (including `steward`) MUST live strictly under `.agents/skills/` and MUST NOT be mixed into `skills/`, `.claude/skills/`, or embedded into the `arks` binary (remove `.claude/skills/steward`).
4. No second copy of any shipped `SKILL.md` may exist anywhere in the repository. All plugin manifests (`.claude-plugin/`, `plugin.json`, etc.) and `crates/arks-agent` MUST reference `skills/` directly (relative path / compile-time `include_str!`).

## 2. Canonical Built-In Skill Set & `strip-double-prefix` Namespace (`main` and `v2.0`)

On **`main`** and **`v2.0`**, product-shipped skills adopt the **`strip-double-prefix`** single `arks` namespace policy so plugin-scoped skill invocations resolve cleanly as `arks:<skill-name>` (e.g., `arks:stacked-pr`) rather than `arks:arks-stacked-pr`.

The four Core skills (`arks-lines: "v1,v2"`) work out of the box using Git-compatible `arks` commands (`arks`, `arks pr` / `arks hub pr`, `arks config`) with optional **`v2.x` Kinetic** sections. The four Kinetic skills (`arks-lines: "v2"`) teach **`arks v2.0`** Kinetic workflows while keeping standard `.git` purity:

| Skill Directory (`main`, `v2.0`) | Lines | Purpose & Behavioral Contract |
|---|---|---|
| `skills/stacked-pr/SKILL.md` | `v1,v2` | Decompose multi-layer work into small stacked PRs (`Spec/Model -> Core/API -> UI/Test`), chain branch bases (`--base <parent-branch>`), record `Depends on #<pr>`, and restack downstream branches (`arks rebase --onto` + `arks push --force-with-lease`). |
| `skills/parallel-lane/SKILL.md` | `v1,v2` | Inspect open PRs before branching, avoid shared hot-file collisions (`Cargo.toml`, `package.json`, lockfiles, routers), convert colliding parallel work into stacked PRs, and use `arks worktree` / `arks workspace` isolation on v2. |
| `skills/change-id/SKILL.md` | `v1,v2` | Attach and preserve stable `Arks-Change-Id` commit trailers across `commit --amend`, `rebase`, and stack restacking so revision evolution stays traceable across force-pushes. |
| `skills/merge-order/SKILL.md` | `v1,v2` | Inspect open PR stacks, `Depends on #N` chains, and overlapping files to compute a conflict-free base-first merge order and restack downstream child branches. |
| `skills/kinetic-flow/SKILL.md` | `v2` | Guides opt-in `arks kinetic enable`/`disable`, Smartlog (`arks sl`), `arks draft`, `arks amend --to`, `arks absorb`, `arks split`/`fold`/`compose`/`converge`, non-blocking `arks conflict list|inspect`, lock-free `arks undo --preview`/`arks op log|restore`, portable `arks history status|export|import|sync`, and guarded auto-snapshot gates. |
| `skills/kinetic-workspaces/SKILL.md` | `v2` | Guides multi-agent isolation using Tier 1A zero-disk `--in-memory` workspaces (`arks workspace spawn|exec|list|remove`), Tier 1B `--cow --profile` sparse profiles (`.arks/profiles/*.toml`), `arks workspace scan`, and unified `arks lease acquire|check|release|list --json`. |
| `skills/kinetic-swarm/SKILL.md` | `v2` | Guides speculative candidate exploration (`arks sandbox fork|write|commit|eval|promote|discard`), SHA-256 verification attestations, atomic `arks swarm integrate --onto` + `arks undo`, `arks revset` queries, and zero-checkout Headless Cloud Commit API workflows. |
| `skills/kinetic-stack-push/SKILL.md` | `v2` | Guides contention-free trunk integration via server-side `arks push origin --onto main`, stacked PR lifecycle (`arks stack submit|sync|status`, `arks sl --live`), Commit Fabric draft recovery (`arks kinetic fabric sync|list|recover`), and Zero-Node Graph UI (`arks ui --check --json`, distinct from terminal `arks gui`). |

## 3. Multi-Ecosystem Single-Source Plugin Manifests (Normative)

Root-level and hidden plugin manifests are explicitly permitted as orthogonal plugin overlays compatible with [[sot:root/structural-conventions]] §7.24 (`15-structural-conventions`) and [[sot:root/public-surface]] (`80-public-surface`), sharing the single canonical `./skills` tree with zero duplicated skill files, 100% English-only prose, and zero Hangul:

1. **Agent Plugins 1.0 (repo root):**
   - `plugin.json`: `$schema`, `name: "arks"`, `displayName`, `version: "2.1.0"`, `logo: "assets/logo.svg"`, English `suggestedPrompts`.
   - `mcp.json`: `mcpServers.arks` -> `arks mcp serve --stdio --read-only`, `type: "stdio"`.
2. **Antigravity (AGY) native plugin bundle (in-repo):**
   - `mcp_config.json` (read-only stdio `arks` MCP configuration).
   - `hooks.json` (invoking `node ./scripts/arks-gap-hook.mjs`).
   - `rules/AGENTS.md`, `agents/arks-kinetic-operator.md`, `scripts/arks-gap-hook.mjs`, `assets/logo.svg` (all 100% English, 0 Hangul, open-core pure).
3. **Claude Code Plugin:**
   - `.claude-plugin/plugin.json`: `name: "arks"`, `version: "2.1.0"`, `skills: "./skills"`, `mcpServers`.
   - `.claude-plugin/marketplace.json`: `name: "modootoday-arks"`, `owner: { "name": "modootoday" }`, `plugins: [{ "name": "arks", "source": "./", "strict": true, "description": "..." }]`.
4. **Gemini CLI Extension:**
   - `gemini-extension.json`: `name: "arks"`, `version: "2.1.0"`, `mcpServers.arks`.
5. **User installation flows:**
   - Claude Code: `claude plugin marketplace add modootoday/arks` and `claude plugin install arks@modootoday-arks`.
   - Multi-agent CLIs (`skills.sh` / `vercel-labs/skills`): `npx skills add modootoday/arks`.
   - Packaging overlays (`packaging/npm`, `packaging/pypi`) MAY include `skills/` passively for package-level skill discovery without adding any runtime dependency on `pmcp` or Node.js.

## 4. CLI Surface: `arks agent skills` (Normative)

Extends [[sot:root/arks-agent-cli-surface]] inside the single `arks` binary (internal crate `arks-agent`; never spawns `git`, `gh`, `node`, or `npx`):

| Subcommand | Behavior |
|---|---|
| `arks agent skills list [--line <all\|v1\|v2>] [--json]` | Lists compiled-in skills matching `--line` (default `all`) with `name`, `description`, and supported `v1`/`v2` lines. |
| `arks agent skills show <name>` | Prints the canonical `SKILL.md` body of `<name>` to stdout (pipe-friendly for any custom agent or prompt). Resolves canonical (`stacked-pr`), namespaced (`arks:stacked-pr`), and legacy (`arks-stacked-pr`) forms. |
| `arks agent skills install [OPTIONS]` | By default installs matching built-in `SKILL.md` bytes offline directly into `.agents/skills` (`--scope project`), `~/.agents/skills` (`--scope user` / `-g`), or `--dir <path>` with zero Node.js, `npx`, or network dependency. Fails closed (exit code 2) on `--agent <name>` with a manual `npx` command hint. |
| `arks agent skills doctor [--line <all\|v1\|v2>] [--scope project\|user] [--dir <path>] [--json]` | Audits installed skill files in `.agents/skills` (or `--dir <path>`) against compiled-in canonical bytes, detects stale legacy `arks-*` directories (`legacy` status) with migration guidance, and reports `clean`, `missing`, `outdated`, or `legacy`. |

### `install` & Filter Options

- `--line <all|v1|v2>`: filters skills to `all` (default), `v1` (skills supporting `v1`), or `v2` (skills supporting `v2`); unknown `--line` values fail closed with exit code 2.
- Default (offline): writes compiled-in `SKILL.md` files directly to `.agents/skills` (`--scope project`, default) or `~/.agents/skills` (`--scope user` / `-g` / `--global`) with zero subprocess spawns.
- `--offline` (also `-y` / `--yes`): accepted as idempotent compatibility flags (offline write is always the default).
- `--skill <name>`: selects specific built-in skill(s) (repeatable; overrides `--line` when specified); resolves canonical (`stacked-pr`), namespaced (`arks:stacked-pr`), and legacy (`arks-stacked-pr`) forms.
- `--dir <path>`: explicit destination directory override.
- `--agent <name>` (also `-a <name>`): unsupported in the built-in offline installer; fails closed with exit code 2 and prints the equivalent manual `npx --yes skills add modootoday/arks ...` command for external execution.
- `--dry-run`: prints the planned file writes without mutating disk.
- `--force`: overwrites locally modified `SKILL.md` files (default refuses to clobber unmatching local edits and exits 1).

## 5. Dual-Line Shipping & Verification Gates

1. **Dual-line shipping policy:**
   - `main` and `v2.0` ship the 8 stripped skills (`stacked-pr`, `parallel-lane`, `change-id`, `merge-order`, `kinetic-flow`, `kinetic-workspaces`, `kinetic-swarm`, `kinetic-stack-push`) and the multi-ecosystem plugin manifests (`2.1.0`).
   - `v1.0` (`feature_freeze: true`) keeps the 4 `arks-*` Core skills (`arks-stacked-pr`, `arks-parallel-lane`, `arks-change-id`, `arks-merge-order`) without breaking directory/name rename, receiving only the YAML `#PR`/`#N` quoting fix, `arks pr`/`arks config` consistency fixes, and CLI YAML parser test hardening (`0` Kinetic).
2. **Mandatory verification gates before Claimed:**
   - Real YAML frontmatter parser validation (`#PR`/`#N` tokens preserved intact in parsed `description`, `agentskills.io` constraints satisfied, `< 500` lines, 0 Hangul).
   - All 7 JSON manifest validations (`plugin.json`, `mcp.json`, `mcp_config.json`, `hooks.json`, `.claude-plugin/plugin.json`, `.claude-plugin/marketplace.json`, `gemini-extension.json`): `name == "arks"` on plugin/extension entries, version alignment (`2.1.0`), all relative paths exist on disk, 0 Hangul.
   - `cargo test -p arks-agent` (byte-equality between embedded strings and `<repo-root>/skills/*/SKILL.md`, canonical/`arks:*`/`arks-*` resolution, `doctor` legacy detection, offline `install`/`--line`/`--dry-run`/`--force`).
   - `cargo clippy -p arks-agent --all-targets -- -D warnings`.
   - `cargo fmt --check`.
   - `spec check` (`0` errors / `0` warnings).
   - `claude plugin validate`.
   - `arks mcp serve --stdio --read-only --once`.
   - `0` forbidden `git`/`gh`/`node`/`npx` subprocess spawns in `crates/arks-agent`.
