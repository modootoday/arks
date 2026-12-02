---
id: research:root/20261202120000
title: Agentic coding skills ecosystem, discovery paths, and universal distribution survey
status: active
created: 2026-12-02T12:00:00Z
updated: 2026-12-02T12:00:00Z
tags: [research, agent-skills, agentskills, claude-plugin, cursor, codex, copilot, gemini, distribution]
rel:
  depends_on:
    - sot:root/arks-agent-product-intent
    - sot:root/arks-agent-cli-surface
    - sot:root/public-surface
    - sot:root/multi-line-maintenance-and-session-topology
---

# Agentic coding skills ecosystem, discovery paths, and universal distribution survey

Survey date: **2026-12-02 UTC**.
Scope: primary-source survey of how real-world AI coding agents discover, install, and operate reusable workflow skills (`SKILL.md`), and how `arks` (a general-purpose Git-compatible CLI shipping on `v1.x` and `v2.x`) can distribute built-in skills from a **single canonical source** without requiring niche middleware such as `pmcp`. This note makes no product Claimed assertion.

## 1. Problem Statement

Even when a repository uses `arks` and stacked-PR tooling, mainstream AI coding agents default to legacy single-branch Git habits (`checkout -b feat/x main` -> PR targeting `main`). The result is flat fan-out PR topologies off `main`, hot-file collisions across concurrent agent sessions, and oversized monolithic PRs.

Relying solely on niche MCP skill-discovery tools (e.g., `pmcp`) fails mainstream adoption because real-world developers operate directly inside **Claude Code**, **Cursor**, **GitHub Copilot**, **OpenAI Codex CLI/IDE**, **Google Gemini CLI / Antigravity**, **Windsurf**, and **OpenCode**.

## 2. Open Standard Convergence (`agentskills.io`)

Primary source: [Agent Skills Specification](https://agentskills.io/specification) (Linux Foundation / LF Projects, LLC).

All major 2025-2026 AI coding agents have converged on the **Agent Skills** open directory format:

- Each skill is a directory `<skill-name>/` containing a mandatory `SKILL.md` file with YAML frontmatter (`name`, `description`, optional `license`, `compatibility`, `metadata`, `allowed-tools`) and Markdown instructions (`< 500` lines recommended for progressive disclosure).
- Optional sibling directories: `references/`, `scripts/`, `assets/`.
- `name` MUST be 1-64 lowercase alphanumeric + hyphen characters matching the parent directory name (no leading/trailing/consecutive hyphens).
- Progressive disclosure: agents load only `name` + `description` (~100 tokens) at startup and load the full `SKILL.md` body on demand when a task matches.

## 3. Real-World Agent Discovery & Installation Matrix

| AI Coding Agent | Project-Local Skill Paths | User-Global Skill Paths | Primary User Installation Flow | Primary Source |
|---|---|---|---|---|
| **Claude Code** | `.claude/skills/`, `.agents/skills/` | `~/.claude/skills/`, plugin cache | Embedded marketplace: `claude plugin marketplace add <owner>/<repo>` -> `claude plugin install <plugin>@<marketplace>` (reads `.claude-plugin/marketplace.json`) | [Claude Code Create a Marketplace](https://code.claude.com/docs/en/plugins/create-marketplace) |
| **Cursor** | `.cursor/skills/`, `.claude/skills/`, `.codex/skills/`, `.agents/skills/` | `~/.cursor/skills/` (Cloud Agents sync), `~/.claude/skills/`, `~/.codex/skills/` | UI / `npx skills add <owner>/<repo>` / copying into `.cursor/skills/` or `~/.cursor/skills/` | [Cursor Agent Skills Docs](https://cursor.com/docs/skills) |
| **GitHub Copilot** (VS Code, CLI, Cloud Agent, Code Review) | `.github/skills/`, `.claude/skills/`, `.agents/skills/` | `~/.copilot/skills/` | Commit to `.github/skills/` or `.agents/skills/`, or `npx skills add <owner>/<repo>` | [GitHub Copilot Agent Skills](https://docs.github.com/en/copilot/concepts/customizations/agent-skills) |
| **OpenAI Codex** (CLI & IDE) | `.agents/skills/`, `.codex/skills/` | `~/.agents/skills/`, `~/.codex/skills/` | `npx skills add <owner>/<repo>` or copying into `.agents/skills/` / `.codex/skills/` | [OpenAI Codex Build Skills](https://developers.openai.com/codex/build-skills) |
| **Google Gemini CLI / Antigravity** | `.gemini/skills/`, `.agents/skills/` | `~/.gemini/skills/`, `~/.agents/skills/` | `npx skills add <owner>/<repo>` or copying into `.gemini/skills/` / `.agents/skills/` | [Gemini CLI Agent Skills](https://geminicli.com/docs/cli/skills/) |
| **Multi-Agent CLI (`skills.sh`)** | Auto-detects 40+ agents (OpenCode, Windsurf, Roo, Cline, etc.) | Global (`-g`) across detected agents | `npx skills add <owner>/<repo>` — scans top-level `skills/*/SKILL.md` in GitHub repos | [vercel-labs/skills](https://github.com/vercel-labs/skills) |

## 4. Key Architectural Findings

1. **Top-level `skills/` is the universal single canonical source for product-shipped skills.**
   - In `modootoday/arks`, `.agents/skills/` already holds internal repository-development skills (for developing `arks` itself, registered in `spec.toml`). Mixing end-user product skills into `.agents/skills/` would pollute every external user's `npx skills add modootoday/arks` install with internal `arks` governance skills.
   - Placing product-shipped skills at top-level `skills/<skill-name>/SKILL.md` keeps internal vs. shipped skills cleanly separated and is automatically discovered by `npx skills add modootoday/arks`.
2. **Embedded marketplace inside `modootoday/arks` eliminates external duplication.**
   - Per [Claude Code Create a Marketplace](https://code.claude.com/docs/en/plugins/create-marketplace), a GitHub repository becomes a self-hosted plugin marketplace by committing `.claude-plugin/marketplace.json` (plus `.claude-plugin/plugin.json` declaring `"skills": "./skills"`).
   - Relative path `"source": "./"` (or plugin subdirectory referencing canonical skills without copying) requires zero separate marketplace repository and zero duplicate `SKILL.md` files.
3. **Offline native CLI installer (`arks agent skills install`) removes Node.js and network prerequisites.**
   - Developers using `arks` via Rust (`cargo install`), Homebrew, Scoop, or standalone binaries may not have Node.js (`npx`) or Claude Code installed.
   - Compiling `skills/*/SKILL.md` directly into `crates/arks-agent` via `include_str!` enables `arks agent skills install --agent auto|claude|cursor|codex|copilot|gemini|agents|all --scope project|user` completely offline with zero external subprocesses.
4. **Cross-line (`v1.0` + `v2.0`) compatibility requires progressive instructions.**
   - Per `.github/release-lines.json`, `v1.0` is pure Git-compatible 1.x (no Kinetic commands) while `v2.0` adds Kinetic extensions.
   - Built-in skills MUST work on `v1.x` using standard Git-compatible `arks` + `arks hub` commands (`checkout -b`, `rebase --onto`, `commit --trailer`, `push --force-with-lease`, `hub pr create --base`) and provide optional `v2.x` Kinetic acceleration sections where applicable.

## 5. Primary Sources

- Agent Skills Open Specification: https://agentskills.io/specification
- Agent Skills Client Implementation Guide: https://agentskills.io/client-implementation/adding-skills-support
- Claude Code Create a Marketplace: https://code.claude.com/docs/en/plugins/create-marketplace
- Claude Code Marketplace Reference: https://code.claude.com/docs/en/plugins/marketplace-reference
- Cursor Agent Skills Documentation: https://cursor.com/docs/skills
- GitHub Copilot Agent Skills Documentation: https://docs.github.com/en/copilot/concepts/customizations/agent-skills
- OpenAI Codex Build Skills: https://developers.openai.com/codex/build-skills
- Google Gemini CLI Agent Skills: https://geminicli.com/docs/cli/skills/
- Vercel Labs Open Skills CLI (`skills.sh`): https://github.com/vercel-labs/skills
