---
id: plan:root/20261202121000
title: Built-in Agent Skills and embedded marketplace rollout plan (v1 + v2)
status: active
created: 2026-12-02T12:10:00Z
updated: 2026-12-02T12:10:00Z
tags: [plan, agent-skills, marketplace, arks-agent, v1, v2]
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
