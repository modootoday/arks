---
id: adr:root/20261202120500
title: Adopt built-in Agent Skills, embedded marketplace, and offline arks agent skills installer across v1 and v2
status: active
created: 2026-12-02T12:05:00Z
updated: 2026-12-02T12:05:00Z
tags: [adr, agent-skills, marketplace, cli, v1, v2, single-source]
rel:
  depends_on:
    - research:root/20261202120000
    - sot:root/arks-agent-product-intent
    - sot:root/arks-agent-cli-surface
    - sot:root/multi-line-maintenance-and-session-topology
---

# Adopt built-in Agent Skills, embedded marketplace, and offline `arks agent skills` installer across v1 and v2

Date: **2026-12-02 UTC**.

## Context

Users adopting `arks` with mainstream AI coding agents (Claude Code, Cursor, GitHub Copilot, OpenAI Codex, Gemini CLI, Windsurf, OpenCode) continue to open flat `main`-based PRs unless their agents are taught stacked-PR, parallel-lane, and change-ID workflows. Niche MCP-only discovery (`pmcp`) does not reach mainstream developers. Meanwhile, duplicating skills into a separate marketplace repository causes version drift between `arks` releases and skill prose.

## Decision

1. **Single Canonical Source (`skills/`):** Product-shipped Agent Skills live exclusively at `<repo-root>/skills/<skill-name>/SKILL.md` in `modootoday/arks`, conforming to the open [Agent Skills Specification](https://agentskills.io/specification). Internal repo-development skills remain strictly separated under `.agents/skills/`.
2. **Embedded Marketplace in `modootoday/arks`:** Commit `.claude-plugin/plugin.json` and `.claude-plugin/marketplace.json` inside `modootoday/arks` itself, referencing the canonical `./skills` tree with zero duplicated skill files. Users install via `claude plugin marketplace add modootoday/arks && claude plugin install arks@modootoday-arks` or `npx skills add modootoday/arks`.
3. **Delegated + Offline CLI (`arks agent skills`):** Embed the canonical `skills/*/SKILL.md` files into `crates/arks-agent` at compile time (`include_str!`) and expose `arks agent skills <list|show|install|doctor>` inside the single `arks` binary. By default, `install` delegates to `npx --yes skills add modootoday/arks` so `arks` does not maintain fragile per-IDE dot-directory tables; `--offline` or `--dir <path>` writes compiled-in bytes directly to `.agents/skills` (or the specified path) with zero Node.js, network, or `pmcp` dependency.
4. **Dual-Line Common Feature (`v1.0` + `v2.0` + `main`):** Per explicit owner directive, built-in Agent Skills and `arks agent skills` are a common cross-line capability shipped on **both `v1.0` (1.x GA LTS) and `v2.0` (2.x)** as well as `main`. Skill bodies MUST default to `v1.x` Git-compatible `arks` commands and layer `v2.x` Kinetic accelerations progressively.
5. **Open-Core Purity:** Shipped skills and marketplace manifests MUST remain 100% open-source, self-contained, and vendor-neutral (zero references to private hosted SaaS domains or billing).

## Consequences

- **Positive:** Every major AI coding agent gains first-class, one-command installation of `arks` workflows directly from `modootoday/arks` or offline from the `arks` binary itself, with a single source of truth and zero copy drift.
- **Trade-off:** `v1.0` (`feature_freeze: true` in `.github/release-lines.json`) receives an explicit owner-approved additive port (`port/v1.0`) for `skills/`, `.claude-plugin/`, and `arks agent skills` while keeping all Git-compat core behavior untouched.
- **Verification:** CI validates frontmatter schema, single-source parity (embedded bytes == `skills/*/SKILL.md`), JSON syntax of `.claude-plugin/*.json`, English-only prose, and offline `arks agent skills install` unit/integration tests across Linux/macOS/Windows paths.
