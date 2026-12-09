# Optional `arks` Per-Runtime Hooks (`@modootoday/arks-runtime-hooks`)

The default `arks` plugin ships **runtime-neutral surfaces only** (`arks mcp serve --stdio --read-only`, `.agents/skills`, and an optional `AGENTS.md` block). Repository policy enforcement without runtime-specific hooks uses `arks policy check --json -- <argv...>` directly.

Install from this optional directory only when you explicitly want per-runtime hook wiring:

## Behavior

- **Command rewriting is OFF by default everywhere** (including Kinetic-enabled repositories). Rewriting allowlisted read-only `git`/`gh` commands to `arks` runs ONLY when `[agent] rewrite_git_reads = true` is set in `.arks/policy.toml` or `ARKS_AUTO_REWRITE=1` is exported, and applies only to runtimes with verified input-rewrite payloads:
  - Antigravity (`run_command`, `PreToolUse`)
  - Claude Code (`Bash`, `PreToolUse`)
- **Gemini CLI (`BeforeTool` / `AfterTool`, `run_shell_command`) and Codex CLI (`shell`, `shell_command`, `exec_command`, `local_shell`)**: support policy enforcement (`ARKS_HOOK_POLICY=enforce`) and local gap logging (`~/.local/state/arks/command-gaps.jsonl`), **without** input rewriting.
- Bypass rewriting or gap logging on individual commands with `# arks-oracle` or `ARKS_AUTO_REWRITE=0`.

## Manifests

- Antigravity: `antigravity/hooks.json` (`PreToolUse` / `PostToolUse`, `node ./scripts/arks-gap-hook.mjs`)
- Claude Code: `claude-code/hooks.json` (`PreToolUse` / `PostToolUse`, `node "${CLAUDE_PLUGIN_ROOT}/scripts/arks-gap-hook.mjs"`)
- Gemini CLI: `gemini-cli/hooks.json` (`BeforeTool` / `AfterTool`, `node ./scripts/arks-gap-hook.mjs`)
- Codex CLI: point your shell pre/post hook at `<path-to-contrib/runtime-hooks>/scripts/arks-gap-hook.mjs`
