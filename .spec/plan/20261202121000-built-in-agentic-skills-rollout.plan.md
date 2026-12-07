---
id: plan:root/20261202121000
title: Built-in Agent Skills and embedded marketplace rollout plan (v1 + v2)
status: active
created: 2026-12-02T12:10:00Z
updated: 2026-12-08T00:00:00Z
tags: [plan, agent-skills, marketplace, plugin-standard, arks-agent, v1, v2]
rel:
  depends_on:
    - research:root/20261202120000
    - adr:root/20261202120500
    - sot:root/arks-built-in-agentic-skills
---

# Built-in Agent Skills and embedded marketplace rollout plan (v1 + v2)

## Phases

| Phase | Scope | Exit Criteria |
|---|---|---|
| **AS1 · Research & Spec** | Primary-source survey (`research:root/20261202120000`), ADR (`adr:root/20261202120500`), SoT (`sot:root/arks-built-in-agentic-skills`), and this plan on `main`. | `spec check` clean (0 errors / 0 warnings); primary sources cited; zero Hangul. |
| **AS2 · Canonical `skills/` & `.claude-plugin/`** | Author the 4 canonical `skills/*/SKILL.md` files (`arks-stacked-pr`, `arks-parallel-lane`, `arks-change-id`, `arks-merge-order`) and embedded `.claude-plugin/{plugin,marketplace}.json`. | All 4 skills pass `agentskills.io` frontmatter & `<500` line rules; zero duplicate copies; valid JSON. |
| **AS3 · `arks agent skills` CLI** | Embed `skills/*/SKILL.md` into `crates/arks-agent` (`include_str!`) and wire `arks agent skills <list\|show\|install\|doctor>` into `crates/arks-cli`. | Scoped `cargo test -p arks-agent -p arks-cli` PASS; offline install & doctor tests green; zero forbidden subprocesses. |
| **AS4 · Dual-Line Port & Public Docs** | Port AS2+AS3 cleanly to `v1.0` (`port/v1.0`) and `v2.0` (`port/v2.0`); add human-facing install guide in `docs/` (`Claude Code`, `Cursor`, `Copilot`, `Codex`, `Gemini`, `npx skills add`, `arks agent skills install`). | CI green on `main`, `v1.0`, and `v2.0`; release ledger updated per `release-lines.json`. |
| **AS5 · Multi-Ecosystem Plugin Standard & Stripped Namespace Rollout** | Rename `skills/` to the 8 `strip-double-prefix` directories (`stacked-pr`, `parallel-lane`, `change-id`, `merge-order`, `kinetic-flow`, `kinetic-workspaces`, `kinetic-swarm`, `kinetic-stack-push`) on `main` and `v2.0`; safely quote `#PR`/`#N` YAML `description` fields and standardize `arks pr` / `arks config` examples; ship multi-ecosystem single-source manifests (`plugin.json`, `mcp.json`, `mcp_config.json`, `hooks.json`, `rules/AGENTS.md`, `agents/arks-kinetic-operator.md`, `scripts/arks-gap-hook.mjs`, `assets/logo.svg`, `.claude-plugin/{plugin,marketplace}.json`, `gemini-extension.json` at `2.1.0`); remove `.claude/skills/steward` so maintainer skills live strictly under `.agents/skills/`; add `show`/`--skill` canonical + `arks:*` + legacy `arks-*` resolution and `doctor` `legacy` detection in `arks-agent`; port only non-breaking YAML quoting, `arks pr`/`arks config` consistency, and YAML parser test hardening to `v1.0` (retaining 4 `arks-*` Core skills, 0 Kinetic). | Real YAML frontmatter parser keeps `#PR`/`#N` intact; all 7 JSON manifests pass schema, `name == "arks"`, `2.1.0` alignment, path-existence, and 0-Hangul checks; `cargo test -p arks-agent`, `cargo clippy -p arks-agent --all-targets -- -D warnings`, and `cargo fmt --check` pass; `spec check` clean (`0` errors / `0` warnings); `claude plugin validate` and `arks mcp serve --stdio --read-only --once` pass; `0` forbidden subprocesses in `crates/arks-agent`. |
