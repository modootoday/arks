---
id: adr:root/20261202120500
title: Adopt built-in Agent Skills, embedded marketplace, and offline arks agent skills installer across v1 and v2
status: active
created: 2026-12-02T12:05:00Z
updated: 2026-12-08T00:00:00Z
tags: [adr, agent-skills, marketplace, plugin-standard, cli, v1, v2, single-source]
rel:
  depends_on:
    - research:root/20261202120000
    - sot:root/arks-agent-product-intent
    - sot:root/arks-agent-cli-surface
    - sot:root/structural-conventions
    - sot:root/multi-line-maintenance-and-session-topology
---

# Adopt built-in Agent Skills, embedded marketplace, and offline `arks agent skills` installer across v1 and v2

Date: **2026-12-02 UTC** (amended **2026-12-08 UTC**).

## Context

Users adopting `arks` with mainstream AI coding agents (Claude Code, Cursor, GitHub Copilot, OpenAI Codex, Gemini CLI, Antigravity, Windsurf, OpenCode) continue to open flat `main`-based PRs unless their agents are taught stacked-PR, parallel-lane, and change-ID workflows. Niche MCP-only discovery (`pmcp`) does not reach mainstream developers. Meanwhile, duplicating skills into a separate marketplace repository causes version drift between `arks` releases and skill prose.

## Decision

1. **Single Canonical Source (`skills/`) & `strip-double-prefix` Namespace:** Product-shipped Agent Skills live exclusively at `<repo-root>/skills/<skill-name>/SKILL.md` in `modootoday/arks`, conforming to the open [Agent Skills Specification](https://agentskills.io/specification). On `main` and `v2.0`, the 8 canonical directories use the `strip-double-prefix` single `arks` namespace (`stacked-pr`, `parallel-lane`, `change-id`, `merge-order`, `kinetic-flow`, `kinetic-workspaces`, `kinetic-swarm`, `kinetic-stack-push`) so plugin-scoped invocation resolves cleanly as `arks:<skill-name>` without double-prefix redundancy. Internal repo-development skills (including `steward`) remain strictly separated under `.agents/skills/`.
2. **Embedded Marketplace & Multi-Ecosystem Single-Source Manifests in `modootoday/arks`:** Alongside `.claude-plugin/plugin.json` and `.claude-plugin/marketplace.json`, `modootoday/arks` ships orthogonal single-source plugin overlays at repository root (`plugin.json` + `mcp.json` for Agent Plugins 1.0, `mcp_config.json` + `hooks.json` + `rules/AGENTS.md` + `agents/arks-kinetic-operator.md` + `scripts/arks-gap-hook.mjs` + `assets/logo.svg` for Antigravity native bundles, and `gemini-extension.json` for Gemini CLI Extensions) compatible with [[sot:root/structural-conventions]] §7.24. All manifests share `name: "arks"`, version `2.1.0`, and reference the canonical `./skills` tree with zero duplicated `SKILL.md` files. Users install via `claude plugin marketplace add modootoday/arks && claude plugin install arks@modootoday-arks` or `npx skills add modootoday/arks`.
3. **Offline-by-Default CLI (`arks agent skills`):** Embed the canonical `skills/*/SKILL.md` files into `crates/arks-agent` at compile time (`include_str!`) and expose `arks agent skills <list|show|install|doctor>` inside the single `arks` binary with zero `git`, `gh`, `node`, or `npx` subprocess spawns. By default, `install` writes compiled-in bytes offline directly into `.agents/skills` (`--scope project`), `~/.agents/skills` (`--scope user`), or `--dir <path>` with zero Node.js, network, or `pmcp` dependency; `--agent <name>` fails closed (exit code 2) with a manual `npx` command hint. Both `show <name>` and `--skill <name>` resolve canonical (`stacked-pr`), namespaced (`arks:stacked-pr`), and legacy (`arks-stacked-pr`) forms, while `doctor` detects stale legacy `arks-*` directories (`legacy` status) and emits migration guidance.
4. **Dual-Line Common Feature (`v1.0` + `v2.0` + `main`):** Per explicit owner directive, built-in Agent Skills and `arks agent skills` are a common cross-line capability shipped on **both `v1.0` (1.x GA LTS) and `v2.0` (2.x)** as well as `main`. Skill bodies MUST default to `v1.x` Git-compatible `arks` commands (`arks pr` / `arks hub pr`, `arks config`) and layer `v2.x` Kinetic accelerations progressively. To preserve non-breaking stability on `v1.0` (`feature_freeze: true`), `v1.0` retains the 4 `arks-*` Core skill names and receives only YAML `#PR`/`#N` quoting fixes, `arks pr`/`arks config` consistency fixes, and CLI YAML parser test hardening (`0` Kinetic).
5. **Open-Core Purity:** Shipped skills and marketplace/plugin manifests MUST remain 100% open-source, English-only (zero Hangul), self-contained, and vendor-neutral (zero references to private hosted SaaS domains or billing).

## Consequences

- **Positive:** Every major AI coding agent (Agent Plugins 1.0, Antigravity, Claude Code, Gemini CLI, `skills.sh`) gains first-class, single-source installation of `arks` workflows directly from `modootoday/arks` or offline from the `arks` binary itself, with zero copy drift and clean `arks:<skill-name>` namespacing on `main` and `v2.0`.
- **Trade-off:** `v1.0` (`feature_freeze: true` in `.github/release-lines.json`) keeps the 4 `arks-*` Core directory names without a breaking rename while receiving non-breaking YAML quoting and command-consistency ports (`port/v1.0`).
- **Verification:** CI validates real YAML frontmatter parsing (`#PR`/`#N` intact), single-source parity (embedded bytes == `skills/*/SKILL.md`), JSON schema/version/path integrity across all 7 manifests, `claude plugin validate`, `arks mcp serve --stdio --read-only --once`, English-only prose (0 Hangul), zero forbidden subprocesses in `crates/arks-agent`, and offline `arks agent skills install|show|doctor` unit/integration tests across Linux/macOS/Windows paths.
