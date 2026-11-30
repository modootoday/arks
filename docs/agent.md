---
title: arks agent
description: Optional LLM review and CEV bots on the same arks binary — clean-room fixture verified
nav_order: 46
sections:
  - what
  - honesty
  - {c: cta, name: next}
---

# arks agent

`arks agent …` is an **explicit extension** for LLM-powered code review and automated consistency/verification checks. It ships on the **same** `arks` binary — there is **no** separate `arks-agent` product release.

Agent features are **not** required for `git`→`arks` alias compatibility, daemon parity, forge-client workflows, or deterministic multi-agent workspaces.

> [!NOTE]
> **Deterministic swarm substrate vs LLM extension:** For deterministic multi-agent primitives — speculative in-memory/CoW sandboxes (`arks sandbox`), SHA-256 verification attestation chains, atomic multi-agent fan-in (`arks swarm integrate`), and the zero-checkout Headless Cloud Commit API (`/api/v1/.../kinetic/*`) — see [Agent swarms & headless API](../kinetic-swarm/). `arks agent …` stays strictly isolated in Ring 7 as an optional LLM review layer.

## What it is (design)

- Nested group: `arks agent <subcommand>…`
- Talks to configured LLM providers over HTTPS; may integrate with local forge APIs via native HTTP
- Must **not** spawn `git` or `gh`
- Never fabricates pass or verification claims in review output

```bash
arks agent --help
arks agent doctor
arks agent provider smoke ollama   # diagnostic check against local Ollama (http://)
arks agent provider smoke --mock   # same, against the in-process openai-compat mock
arks agent review --smoke --mock   # diagnostic review fixture through the mock
```

## Verification status

| Leaf / area | Status |
|-------------|--------|
| `provider` / `config` / `doctor` | **Partial** (TCP connect retry + structured error classification) |
| `provider smoke [ollama\|openai-compat\|--mock]` | **Diagnostic** — exits `0` on a 2xx chat response, `1` when unreachable ([smoke receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031425-claimed-smoke)); never spawns the `ollama` CLI |
| `review --smoke [--mock]` | **Diagnostic** — built-in fixture (+ optional mock server); exits `1` when unreachable ([smoke receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031425-claimed-smoke)) |
| `review` / `cev-check` / `run` / `serve` / `bot` | **Partial** (health + OpenAI-compatible chat proxy; JSON + SSE streaming; `--once` supported) |
| LLM chatbot / review fixture E2E | **Verified** — Docker OpenAI-compatible fixture end-to-end ([agent LLM receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110231959-claimed-agent-llm)); smoke checks remain diagnostics |

**HTTPS & proxy behavior:** `https://` provider endpoints reuse the same TLS stack as the Git remote client (built-in web roots plus `GIT_SSL_CAINFO`, `http.sslCAInfo`, `SSL_CERT_FILE`, `HTTPS_PROXY`, and `NO_PROXY`); untrusted certificates fail closed with a TLS error and exit `1`. Live third-party HTTPS vendor checks are recorded as host-advisory only ([live HTTPS smoke](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125063733-agent-live-https-smoke)).

See [Completeness](../completion/) and specifications: [agent product intent](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-agent-product-intent.sot.md), [agent CLI surface](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-agent-cli-surface.sot.md).

## Next

[Completeness](../completion/) [Forge client](../arks-hub/) [Limits](../limits/) [Contribute](../contribute/)
