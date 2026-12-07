---
title: arks agent
description: Optional LLM review and CEV bots on the same arks binary — clean-room fixture verified
nav_order: 46
sections:
  - what
  - skills
  - honesty
  - {c: cta, name: next}
---

# arks agent

`arks agent …` is an **explicit extension** for built-in Agent Skills management (`arks agent skills …`), LLM-powered code review, and automated consistency/verification checks. It ships on the **same** `arks` binary — there is **no** separate `arks-agent` product release.

Agent features are **not** required for `git`→`arks` alias compatibility, daemon parity, or forge-client workflows.

## What it is (design)

- Nested group: `arks agent <subcommand>…`
- Ships built-in `agentskills.io` workflow skills (`arks agent skills list|show|install|doctor`)
- Talks to configured LLM providers over HTTPS; may integrate with local forge APIs via native HTTP
- Must **not** spawn `git` or `gh`
- Never fabricates pass or verification claims in review output

```bash
arks agent --help
arks agent skills list             # inspect the 8 canonical built-in skills
arks agent skills install          # delegates to: npx --yes skills add modootoday/arks
arks agent skills install --offline # air-gapped install to ./.agents/skills
arks agent doctor
arks agent provider smoke ollama   # diagnostic check against local Ollama (http://)
arks agent provider smoke --mock   # same, against the in-process openai-compat mock
arks agent review --smoke --mock   # diagnostic review fixture through the mock
```

## Built-in Agent Skills

Eight canonical `agentskills.io` skills — 4 Core (`stacked-pr`, `parallel-lane`, `change-id`, `merge-order` for `v1, v2`) and 4 Kinetic (`kinetic-flow`, `kinetic-workspaces`, `kinetic-swarm`, `kinetic-stack-push` for `v2`) — live under [`skills/`](https://github.com/modootoday/arks/tree/main/skills) with multi-ecosystem plugin manifests (`plugin.json`, `.claude-plugin/marketplace.json`, `gemini-extension.json`) at the repository root. See [Built-in Agent Skills](../agent-skills/) for cross-IDE install, plugin setup, offline installation, and `doctor` verification.

## Verification status

| Leaf / area | Status |
|-------------|--------|
| `skills list` / `show` / `install` / `doctor` | **Verified (cross-OS CI)** — `ubuntu-24.04`, `macos-15`, `windows-2025`, MSRV `1.89`, and standalone `cargo package` verified; delegates default `install` to `npx --yes skills add modootoday/arks` with `--offline` fallback |
| `provider` / `config` / `doctor` | **Partial** (TCP connect retry + structured error classification) |
| `provider smoke [ollama\|openai-compat\|--mock]` | **Diagnostic** — exits `0` on a 2xx chat response, `1` when unreachable ([smoke receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031425-claimed-smoke)); never spawns the `ollama` CLI |
| `review --smoke [--mock]` | **Diagnostic** — built-in fixture (+ optional mock server); exits `1` when unreachable ([smoke receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031425-claimed-smoke)) |
| `review` / `cev-check` / `run` / `serve` / `bot` | **Partial** (health + OpenAI-compatible chat proxy; JSON + SSE streaming; `--once` supported) |
| LLM chatbot / review fixture E2E | **Verified** — Docker OpenAI-compatible fixture end-to-end ([agent LLM receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110231959-claimed-agent-llm)); smoke checks remain diagnostics |

**HTTPS & proxy behavior:** `https://` provider endpoints reuse the same TLS stack as the Git remote client (built-in web roots plus `GIT_SSL_CAINFO`, `http.sslCAInfo`, `SSL_CERT_FILE`, `HTTPS_PROXY`, and `NO_PROXY`); untrusted certificates fail closed with a TLS error and exit `1`. Live third-party HTTPS vendor checks are recorded as host-advisory only ([live HTTPS smoke](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125063733-agent-live-https-smoke)).

See [Built-in Agent Skills](../agent-skills/), [Completeness](../completion/), and specifications: [built-in agentic skills](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-built-in-agentic-skills.sot.md), [agent product intent](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-agent-product-intent.sot.md), [agent CLI surface](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-agent-cli-surface.sot.md).

## Next

[Built-in Agent Skills](../agent-skills/) [Completeness](../completion/) [Forge client](../arks-hub/) [Limits](../limits/) [Contribute](../contribute/)
