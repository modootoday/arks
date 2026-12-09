#!/usr/bin/env node
/**
 * Arks Optional Per-Runtime Hooks (`@modootoday/arks-runtime-hooks`).
 * Fail-open advisory/gap-logging + opt-in `.arks/policy.toml` enforcement.
 *
 * Supported runtimes & shell tools:
 * - Antigravity: `run_command` (`antigravity/hooks.json`, `PreToolUse`/`PostToolUse`, supports rewrite when opted in)
 * - Claude Code: `Bash` (`claude-code/hooks.json`, `PreToolUse`/`PostToolUse` via `${CLAUDE_PLUGIN_ROOT}`, supports rewrite when opted in)
 * - Gemini CLI: `run_shell_command` (`gemini-cli/hooks.json`, `BeforeTool`/`AfterTool`, advice/policy/gap-logging only; no rewrite payload)
 * - Codex CLI: `shell`, `shell_command`, `exec_command`, `local_shell` (advice/policy/gap-logging only; no rewrite payload)
 *
 * Read-only command rewriting is OFF by default everywhere (including Kinetic repos); enable only via
 * `ARKS_AUTO_REWRITE=1` or `[agent] rewrite_git_reads = true` in `.arks/policy.toml`.
 *
 * - PreToolUse / BeforeTool: when `ARKS_HOOK_POLICY=enforce`, checks `.arks/policy.toml` via
 *   `arks policy check --json -- <argv...>` fail-closed; when rewriting is explicitly opted in,
 *   emits rewrite payload on `run_command` and `Bash` for allowlisted read-only commands.
 * - PostToolUse / AfterTool: logs scrubbed command-shape observations for unsupported `arks`
 *   errors or non-oracle `git`/`gh` fallbacks to ~/.local/state/arks/command-gaps.jsonl
 *   (or $ARKS_GAP_JOURNAL). Never mutates repository files.
 */

import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const STATE_DIR = path.join(os.homedir(), ".local", "state", "arks");
const CACHE_PATH = path.join(STATE_DIR, "capabilities-cache.json");
const CACHE_TTL_MS = 24 * 60 * 60 * 1000;

const DEFAULT_KNOWN_COMMANDS = new Set([
  "add", "am", "api", "apply", "archive", "auth", "bisect", "blame", "branch",
  "browse", "bundle", "cache", "cat-file", "check-ignore", "checkout", "cherry-pick",
  "clean", "clone", "commit", "commit-tree", "completion", "config", "conflict",
  "daemon", "describe", "diff", "discussion", "draft", "fast-import", "fetch",
  "for-each-ref", "format-patch", "fsck", "gc", "gist", "gpg-key", "grep",
  "hash-object", "help", "history", "hub", "init", "issue", "kinetic", "label",
  "lease", "log", "ls-files", "ls-remote", "ls-tree", "merge", "merge-base",
  "milestone", "mktree", "mv", "notes", "op", "org", "pack-objects", "pr",
  "project", "pull", "push", "read-tree", "rebase", "reflog", "release", "remote",
  "repo", "reset", "restore", "rev-list", "rev-parse", "revert", "revset", "rm",
  "ruleset", "run", "sandbox", "search", "secret", "serve", "shortlog", "show",
  "show-ref", "sl", "sparse-checkout", "ssh-key", "stack", "stash", "status",
  "submodule", "swarm", "switch", "symbolic-ref", "tag", "undo", "ui",
  "update-index", "update-ref", "variable", "version", "workflow", "worktree",
  "workspace", "write-tree", "ws",
]);

const GIT_GLOBAL_VALUE_FLAGS = new Set([
  "-C", "-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env",
]);

const GIT_GLOBAL_BOOL_FLAGS = new Set([
  "-p", "--paginate", "-P", "--no-pager", "--bare", "--no-replace-objects",
  "--literal-pathspecs", "--glob-pathspecs", "--noglob-pathspecs",
  "--icase-pathspecs", "--no-optional-locks",
]);

const CARGO_WIN_ARKS = path.join(os.homedir(), ".cargo", "bin", "arks.exe");

const NPM_WIN_ARKS = path.join(
  os.homedir(),
  "AppData",
  "Roaming",
  "npm",
  "node_modules",
  "@modootoday",
  "arks",
  "node_modules",
  "@modootoday",
  "arks-win32-x64",
  "bin",
  "arks.exe"
);

const SENSITIVE_FLAGS = new Set([
  "--token", "--password", "--secret", "--header", "-H", "--body", "-b",
  "--notes", "-n", "--title", "-t", "-R", "--repo", "-f", "--field",
  "-F", "--raw-field", "--input", "--jq", "-q", "--base", "--head",
  "--label", "--body-file", "-X", "-L",
]);

const UNSUPPORTED_ERR_RE =
  /(?:option not claimed|command not claimed|not yet implemented|NotImplemented|Unknown JSON field|unknown option|unknown flag|unrecognized subcommand|HTTP 404|404 Not Found)/i;

const HANGUL_RE = /[\uac00-\ud7a3\u1100-\u11ff\u3130-\u318f]/g;

function emit(obj) {
  if (obj && typeof obj === "object" && Object.keys(obj).length > 0) {
    process.stdout.write(JSON.stringify(obj));
  }
  process.exit(0);
}

function readStdin() {
  return new Promise((resolve) => {
    let data = "";
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (chunk) => {
      data += chunk;
    });
    process.stdin.on("end", () => resolve(data));
    process.stdin.on("error", () => resolve(""));
  });
}

function resolveJournalPath() {
  const env = String(process.env.ARKS_GAP_JOURNAL || "").trim();
  return env || path.join(STATE_DIR, "command-gaps.jsonl");
}

function resolveArksBinary() {
  const env = String(process.env.ARKS_BIN || "").trim();
  if (env && fs.existsSync(env)) return env;
  if (process.platform === "win32" && fs.existsSync(CARGO_WIN_ARKS)) return CARGO_WIN_ARKS;
  if (process.platform === "win32" && fs.existsSync(NPM_WIN_ARKS)) return NPM_WIN_ARKS;
  return "arks";
}

function scrubText(input) {
  if (!input) return "";
  return String(input)
    .replace(/\bgh[pousr]_[A-Za-z0-9_]{8,}\b/g, "<secret>")
    .replace(/\bgithub_pat_[A-Za-z0-9_]{12,}\b/g, "<secret>")
    .replace(/\bsk-[A-Za-z0-9_-]{10,}\b/g, "<secret>")
    .replace(/\bBearer\s+[A-Za-z0-9._~+/-]+=*/gi, "<secret>")
    .replace(/x-access-token:[^\s@/]+/gi, "<secret>")
    .replace(/-----BEGIN\s+[A-Z0-9 ]+-----/g, "<secret>")
    .replace(/https?:\/\/[^\s'"<>]+/gi, "<url>")
    .replace(/\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b/g, "<email>")
    .replace(/[A-Za-z]:\\[^\s'"]+/g, "<path>")
    .replace(/(?:^|(?<=\s))\/(?:Users|home|tmp|var|private)\/[^\s'"]+/g, "<path>")
    .replace(HANGUL_RE, "?")
    .replace(/\s+/g, " ")
    .trim();
}

function tokenizeSimple(text) {
  const matches = [];
  const re = /"([^"\\]*(?:\\.[^"\\]*)*)"|'([^'\\]*(?:\\.[^'\\]*)*)'|(\S+)/g;
  let m;
  while ((m = re.exec(text)) !== null) {
    matches.push(m[1] ?? m[2] ?? m[3] ?? "");
  }
  return matches.filter(Boolean);
}

function loadCapabilities() {
  try {
    if (fs.existsSync(CACHE_PATH)) {
      const cached = JSON.parse(fs.readFileSync(CACHE_PATH, "utf8"));
      if (
        cached &&
        Array.isArray(cached.commands) &&
        typeof cached.ts === "number" &&
        Date.now() - cached.ts < CACHE_TTL_MS
      ) {
        return {
          version: String(cached.version || "unknown"),
          commands: new Set([...cached.commands, ...DEFAULT_KNOWN_COMMANDS]),
        };
      }
    }
  } catch {}

  try {
    const bin = resolveArksBinary();
    const rawHelp = execFileSync(bin, ["help", "--json"], {
      encoding: "utf8",
      timeout: 1500,
      stdio: ["ignore", "pipe", "ignore"],
    });
    const parsed = JSON.parse(rawHelp);
    const cmds = (parsed?.commands || []).map((c) => c?.name).filter(Boolean);
    let version = "unknown";
    try {
      const rawVer = execFileSync(bin, ["version"], {
        encoding: "utf8",
        timeout: 1000,
        stdio: ["ignore", "pipe", "ignore"],
      });
      const vm = rawVer.match(/([0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.-]+)?)/);
      if (vm) version = vm[1];
    } catch {}
    if (cmds.length > 0) {
      const merged = Array.from(new Set([...cmds, ...DEFAULT_KNOWN_COMMANDS]));
      fs.mkdirSync(STATE_DIR, { recursive: true });
      fs.writeFileSync(
        CACHE_PATH,
        JSON.stringify({ ts: Date.now(), version, commands: merged }),
        "utf8"
      );
      return { version, commands: new Set(merged) };
    }
  } catch {}

  return { version: "unknown", commands: DEFAULT_KNOWN_COMMANDS };
}

function isOracleExempt(cmdLine) {
  if (/#\s*arks-oracle\b/i.test(cmdLine)) return true;
  if (/\bARKS_GAP_IGNORE\s*=\s*1\b/.test(cmdLine)) return true;
  if (/(?:^|[;&|\n])\s*git\s+fsck\b/i.test(cmdLine)) return true;
  return false;
}

function splitShellStatements(cmdLine) {
  const out = [];
  let cur = "";
  let inSingle = false;
  let inDouble = false;
  let escapeNext = false;

  for (let i = 0; i < cmdLine.length; i++) {
    const ch = cmdLine[i];
    if (escapeNext) {
      cur += ch;
      escapeNext = false;
      continue;
    }
    if (ch === "\\" && !inSingle) {
      cur += ch;
      escapeNext = true;
      continue;
    }
    if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
      cur += ch;
      continue;
    }
    if (ch === "\"" && !inSingle) {
      inDouble = !inDouble;
      cur += ch;
      continue;
    }
    if (!inSingle && !inDouble) {
      if (ch === "\r" || ch === "\n" || ch === ";") {
        if (cur.trim()) out.push(cur.trim());
        cur = "";
        continue;
      }
      if ((ch === "&" && cmdLine[i + 1] === "&") || (ch === "|" && cmdLine[i + 1] === "|")) {
        if (cur.trim()) out.push(cur.trim());
        cur = "";
        i += 1;
        continue;
      }
      if (ch === "|") {
        if (cur.trim()) out.push(cur.trim());
        cur = "";
        continue;
      }
    }
    cur += ch;
  }
  if (cur.trim()) out.push(cur.trim());
  return out;
}

function detectCliInvocation(cmdLine) {
  if (!cmdLine) return null;
  const trimmed = cmdLine.trim();

  // Direct CLI or PowerShell `& $arks` / `& "path\to\arks.exe"` segments
  const lines = splitShellStatements(trimmed);
  for (const line of lines) {
    const cleanLine = line.replace(/^\s*&\s+/, "").trim();
    const tokens = tokenizeSimple(cleanLine);
    if (tokens.length === 0) continue;
    let head = path.basename(tokens[0].replace(/^["']|["']$/g, "")).toLowerCase();
    let cli = null;
    if (head === "arks" || head === "arks.exe" || head === "arks.cmd" || head === "$arks") {
      cli = "arks";
    } else if (head === "gh" || head === "gh.exe") {
      cli = "gh";
    } else if (head === "git" || head === "git.exe") {
      cli = "git";
    }
    if (!cli) continue;

    const rest = tokens.slice(1);
    const subcmds = [];
    let subcmdStartIndex = -1;
    let expectGlobalVal = false;
    for (let i = 0; i < rest.length; i++) {
      const tok = rest[i];
      if (expectGlobalVal) {
        expectGlobalVal = false;
        continue;
      }
      if (subcmds.length === 0 && cli === "git") {
        const flagName = tok.includes("=") ? tok.split("=", 1)[0] : tok;
        if (GIT_GLOBAL_VALUE_FLAGS.has(flagName)) {
          if (!tok.includes("=")) expectGlobalVal = true;
          continue;
        }
        if (GIT_GLOBAL_BOOL_FLAGS.has(tok)) continue;
      }
      if (tok.startsWith("-")) break;
      if (/^[a-z0-9][a-z0-9_-]*$/.test(tok)) {
        if (subcmdStartIndex === -1) subcmdStartIndex = i;
        subcmds.push(tok);
        if (subcmds.length >= 2) break;
      } else {
        break;
      }
    }

    const normTokens = [cli];
    let expectArg = false;
    let keptSubs = 0;
    let pastSubcmds = false;
    for (const tok of rest) {
      if (expectArg) {
        normTokens.push("<arg>");
        expectArg = false;
        continue;
      }
      const eqIdx = tok.indexOf("=");
      const flagName = eqIdx !== -1 ? tok.slice(0, eqIdx) : tok;
      if (cli === "git" && !pastSubcmds && keptSubs === 0 && (GIT_GLOBAL_VALUE_FLAGS.has(flagName) || GIT_GLOBAL_BOOL_FLAGS.has(tok))) {
        if (eqIdx !== -1) {
          normTokens.push(`${flagName}=<arg>`);
        } else {
          normTokens.push(tok);
          if (GIT_GLOBAL_VALUE_FLAGS.has(tok)) expectArg = true;
        }
        continue;
      }
      if (tok.startsWith("--")) {
        pastSubcmds = true;
        if (eqIdx !== -1) {
          normTokens.push(`${flagName}=<arg>`);
        } else {
          normTokens.push(tok);
          if (SENSITIVE_FLAGS.has(tok)) expectArg = true;
        }
      } else if (tok.startsWith("-") && tok.length > 1) {
        pastSubcmds = true;
        normTokens.push(tok);
        if (SENSITIVE_FLAGS.has(tok)) expectArg = true;
      } else if (!pastSubcmds && keptSubs < 2 && /^[a-z0-9][a-z0-9_-]*$/.test(tok)) {
        normTokens.push(tok);
        keptSubs += 1;
      } else {
        pastSubcmds = true;
        normTokens.push("<arg>");
      }
    }

    const collapsed = [];
    for (const tok of normTokens) {
      if (tok === "<arg>" && (collapsed[collapsed.length - 1] === "<arg>" || collapsed[collapsed.length - 1] === "<args...>")) {
        collapsed[collapsed.length - 1] = "<args...>";
      } else {
        collapsed.push(tok);
      }
    }

    return {
      cli,
      subcmds,
      subcmdStartIndex,
      topSubcmd: subcmds[0] || "",
      restTokens: rest,
      commandShape: scrubText(collapsed.join(" ")),
    };
  }
  return null;
}

const READONLY_GIT_CMDS = new Set([
  "status", "grep", "log", "diff", "ls-files", "show", "rev-parse", "describe", "shortlog",
]);

const READONLY_GH_PAIRS = new Set([
  "pr view", "pr list", "pr checks", "pr diff", "pr status",
  "issue list", "issue view",
  "repo view", "repo list",
  "run list", "run view",
  "workflow list", "workflow view",
  "release list", "release view",
]);

const GIT_BRANCH_MUTATING = new Set([
  "-d", "-D", "-m", "-M", "-c", "-C", "-f", "--delete", "--move", "--copy", "--force",
  "--edit-description", "--set-upstream-to", "-u", "--unset-upstream",
]);

function hasChainingOrRedirectOutsideQuotes(cmdLine) {
  let inSingle = false;
  let inDouble = false;
  let escapeNext = false;
  for (let i = 0; i < cmdLine.length; i++) {
    const ch = cmdLine[i];
    if (escapeNext) {
      escapeNext = false;
      continue;
    }
    if (ch === "\\" && !inSingle) {
      escapeNext = true;
      continue;
    }
    if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
      continue;
    }
    if (ch === "\"" && !inSingle) {
      inDouble = !inDouble;
      continue;
    }
    if (!inSingle) {
      if (ch === "`") return true;
      if (ch === "$" && cmdLine[i + 1] === "(") return true;
    }
    if (!inSingle && !inDouble) {
      if (ch === "\r" || ch === "\n" || ch === ";" || ch === ">" || ch === "<" || ch === "|" || ch === "&") {
        return true;
      }
    }
  }
  return false;
}

function stripTomlComment(line) {
  let inDouble = false;
  let inSingle = false;
  let escapeNext = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (escapeNext) {
      escapeNext = false;
      continue;
    }
    if (inDouble) {
      if (ch === "\\") {
        escapeNext = true;
      } else if (ch === "\"") {
        inDouble = false;
      }
    } else if (inSingle) {
      if (ch === "'") {
        inSingle = false;
      }
    } else if (ch === "\"") {
      inDouble = true;
    } else if (ch === "'") {
      inSingle = true;
    } else if (ch === "#") {
      return line.slice(0, i);
    }
  }
  return line;
}

function parsePolicyAgentRewrite(policyPath) {
  try {
    const raw = fs.readFileSync(policyPath, "utf8");
    let section = "";
    for (const rawLine of raw.split(/\r?\n/)) {
      const line = stripTomlComment(rawLine).trim();
      if (!line) continue;
      if (line.startsWith("[") && line.endsWith("]") && !line.startsWith("[[")) {
        section = line.slice(1, -1).trim();
        continue;
      }
      if (section !== "agent") continue;
      const eq = line.indexOf("=");
      if (eq === -1) continue;
      const key = line.slice(0, eq).trim();
      const val = line.slice(eq + 1).trim();
      if (key === "rewrite_git_reads") {
        if (val === "true") return true;
        if (val === "false") return false;
      }
    }
  } catch {}
  return null;
}

function resolveCommonGitDir(repoRoot) {
  const dotGit = path.join(repoRoot, ".git");
  let stat;
  try {
    stat = fs.statSync(dotGit);
  } catch {
    return null;
  }
  if (stat.isDirectory()) return dotGit;
  if (!stat.isFile()) return null;

  try {
    const raw = fs.readFileSync(dotGit, "utf8");
    const m = raw.match(/^gitdir:\s*(.+)$/im);
    if (!m) return null;
    const gitDir = path.resolve(repoRoot, m[1].trim());
    const commonMarker = path.join(gitDir, "commondir");
    if (fs.existsSync(commonMarker)) {
      const rel = fs.readFileSync(commonMarker, "utf8").trim();
      if (rel) return path.resolve(gitDir, rel);
    }
    return gitDir;
  } catch {
    return null;
  }
}

function isKineticFormatEnabled(commonDir) {
  if (!commonDir) return false;
  try {
    const raw = fs.readFileSync(path.join(commonDir, "arks", "kinetic", "format"), "utf8");
    const lines = raw
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter(Boolean);
    if (lines[0] !== "arks-kinetic") return false;
    return lines.includes("schema=2") && lines.includes("state=enabled") && !lines.includes("state=disabled");
  } catch {
    return false;
  }
}

function resolveRepoContext(payload) {
  const startRaw = String(payload?.cwd || payload?.workspace || "").trim() || process.cwd();
  let cur = path.resolve(startRaw);
  let policyPath = null;
  let repoRoot = null;

  while (true) {
    if (!policyPath) {
      const candidate = path.join(cur, ".arks", "policy.toml");
      try {
        if (fs.statSync(candidate).isFile()) {
          policyPath = candidate;
        }
      } catch {}
    }
    if (fs.existsSync(path.join(cur, ".git"))) {
      repoRoot = cur;
      break;
    }
    const parent = path.dirname(cur);
    if (parent === cur) break;
    cur = parent;
  }

  const commonDir = repoRoot ? resolveCommonGitDir(repoRoot) : null;
  const kineticEnabled = isKineticFormatEnabled(commonDir);
  const policyRewriteGitReads = policyPath ? parsePolicyAgentRewrite(policyPath) : null;

  return {
    foundRepo: Boolean(repoRoot),
    repoRoot,
    policyPath,
    policyRewriteGitReads,
    kineticEnabled,
    optedIn: Boolean(policyPath || kineticEnabled),
  };
}

function shouldRewriteReadOnly(repoCtx) {
  const envVal = String(process.env.ARKS_AUTO_REWRITE ?? "").trim();
  if (envVal === "0") return false;
  if (repoCtx.policyRewriteGitReads === false) return false;
  if (repoCtx.policyRewriteGitReads === true) return true;
  if (envVal === "1") return true;
  return false;
}

function buildRewriteResponse(toolName, args, rewritten, inv) {
  const normTool = String(toolName || "").trim().toLowerCase();
  const target = inv.subcmds.slice(0, 2).join(" ");
  const reason = `[arks-gap-tracker] auto-rewrote read-only '${inv.cli} ${target}' -> 'arks ${target}' (add # arks-oracle or ARKS_AUTO_REWRITE=0 to bypass)`;

  if (normTool === "run_command") {
    return {
      decision: "allow",
      reason,
      overwrite: { CommandLine: rewritten },
    };
  }
  if (normTool === "bash") {
    const baseInput = args && typeof args === "object" && !Array.isArray(args) ? args : {};
    return {
      hookSpecificOutput: {
        hookEventName: "PreToolUse",
        updatedInput: { ...baseInput, command: rewritten },
        additionalContext: reason,
      },
    };
  }
  return null;
}

function isSafeGhApiGet(restTokens) {
  for (let i = 1; i < restTokens.length; i++) {
    const tok = restTokens[i];
    if (tok === "-X" || tok === "--method") {
      const m = String(restTokens[i + 1] || "").toUpperCase();
      if (m && m !== "GET") return false;
      i += 1;
    } else if (tok.startsWith("-X=") || tok.startsWith("--method=")) {
      const m = tok.split("=", 2)[1].toUpperCase();
      if (m && m !== "GET") return false;
    } else if (
      tok === "-f" || tok === "-F" || tok === "--field" || tok === "--raw-field" || tok === "--input" ||
      tok.startsWith("--field=") || tok.startsWith("--raw-field=") || tok.startsWith("--input=")
    ) {
      return false;
    }
  }
  return true;
}

function isSafeReadOnlyBranch(restTokens, subcmdStartIndex) {
  const start = subcmdStartIndex >= 0 ? subcmdStartIndex + 1 : 1;
  for (let i = start; i < restTokens.length; i++) {
    const tok = restTokens[i];
    if (GIT_BRANCH_MUTATING.has(tok)) return false;
    if (!tok.startsWith("-")) return false;
  }
  return true;
}

function maybeRewriteReadOnly(cmdLine, inv, caps) {
  if (process.env.ARKS_AUTO_REWRITE === "0") return null;
  if (!inv || (inv.cli !== "git" && inv.cli !== "gh")) return null;
  if (!inv.topSubcmd || !caps.commands.has(inv.topSubcmd)) return null;
  if (hasChainingOrRedirectOutsideQuotes(cmdLine)) return null;

  let safe = false;
  if (inv.cli === "git") {
    if (READONLY_GIT_CMDS.has(inv.topSubcmd)) {
      safe = true;
    } else if (inv.topSubcmd === "branch") {
      safe = isSafeReadOnlyBranch(inv.restTokens, inv.subcmdStartIndex);
    }
  } else if (inv.cli === "gh") {
    const pair = inv.subcmds.slice(0, 2).join(" ");
    if (READONLY_GH_PAIRS.has(pair)) {
      safe = true;
    } else if (inv.topSubcmd === "api") {
      safe = isSafeGhApiGet(inv.restTokens);
    }
  }
  if (!safe) return null;

  const rewritten = cmdLine.replace(/^\s*(?:["']?(?:git|gh)(?:\.exe)?["']?)(\s+)/i, "arks$1");
  if (rewritten === cmdLine) return null;
  return rewritten;
}

function appendJournal(record) {
  const journal = resolveJournalPath();
  fs.mkdirSync(path.dirname(journal), { recursive: true });
  fs.appendFileSync(journal, `${JSON.stringify(record)}\n`, "utf8");
}

const SUPPORTED_SHELL_TOOLS = new Set([
  "run_command",
  "bash",
  "shell",
  "shell_command",
  "exec_command",
  "local_shell",
  "run_shell_command",
]);

function isSupportedShellTool(toolName) {
  if (!toolName) return true;
  return SUPPORTED_SHELL_TOOLS.has(String(toolName).trim().toLowerCase());
}

function isEnforcePolicyMode() {
  const mode = String(process.env.ARKS_HOOK_POLICY || "").trim().toLowerCase();
  return mode === "enforce" || mode === "strict";
}

function extractCommandLine(args) {
  const raw = args?.CommandLine ?? args?.commandLine ?? args?.command ?? args?.cmd ?? "";
  if (Array.isArray(raw)) {
    return raw.map((part) => String(part)).join(" ");
  }
  return String(raw || "");
}

function evaluatePolicyCheck(payload, inv) {
  try {
    const cwd = String(payload?.cwd || payload?.workspace || "").trim() || process.cwd();
    const res = spawnSync(
      resolveArksBinary(),
      ["policy", "check", "--json", "--", inv.cli, ...inv.restTokens],
      {
        cwd,
        encoding: "utf8",
        timeout: 3000,
        stdio: ["ignore", "pipe", "pipe"],
      }
    );
    if (res.error || !res.stdout) return null;
    const parsed = JSON.parse(res.stdout);
    if (parsed && parsed.allowed === false) {
      return parsed;
    }
    return null;
  } catch {
    return null;
  }
}

function mainSync(raw) {
  if (!raw || !raw.trim()) return null;
  let payload;
  try {
    payload = JSON.parse(raw);
  } catch {
    return null;
  }

  const rawEvent = String(
    payload?.hookEventName ?? payload?.hook_event_name ?? payload?.event ?? ""
  ).trim().toLowerCase();
  const event =
    rawEvent === "beforetool"
      ? "pretooluse"
      : rawEvent === "aftertool"
        ? "posttooluse"
        : rawEvent;
  if (event !== "pretooluse" && event !== "posttooluse") return null;

  const tc = payload?.toolCall ?? payload?.tool_call ?? {};
  const toolName = String(
    tc?.name ?? tc?.tool_name ?? tc?.toolName ?? payload?.tool_name ?? payload?.toolName ?? ""
  );
  if (!isSupportedShellTool(toolName)) {
    return null;
  }

  const args =
    tc?.args ?? tc?.arguments ?? tc?.input ?? payload?.tool_input ?? payload?.toolInput ?? payload?.args ?? {};
  const cmdLine = extractCommandLine(args);
  if (!cmdLine) {
    return null;
  }

  const inv = detectCliInvocation(cmdLine);
  if (event === "pretooluse" && inv && isEnforcePolicyMode() && (inv.cli === "arks" || inv.cli === "git")) {
    const denied = evaluatePolicyCheck(payload, inv);
    if (denied) {
      const details = Array.isArray(denied.violations)
        ? denied.violations.map((v) => `[${v.key}] ${v.message}`).join("; ")
        : "violates .arks/policy.toml";
      const landHint = denied.land_command ? ` (land via: ${denied.land_command})` : "";
      const reason = `[arks-policy] denied '${inv.cli} ${inv.subcmds.join(" ")}': ${details}${landHint}`;
      const out = { decision: "deny", reason };
      if (toolName.trim().toLowerCase() === "bash") {
        out.hookSpecificOutput = {
          hookEventName: "PreToolUse",
          permissionDecision: "deny",
          permissionDecisionReason: reason,
        };
      }
      return out;
    }
  }

  if (isOracleExempt(cmdLine)) {
    return null;
  }

  if (!inv) {
    return null;
  }

  const repoCtx = resolveRepoContext(payload);

  if (event === "pretooluse") {
    if ((inv.cli === "git" || inv.cli === "gh") && shouldRewriteReadOnly(repoCtx)) {
      const caps = loadCapabilities();
      const rewritten = maybeRewriteReadOnly(cmdLine, inv, caps);
      if (rewritten) {
        return buildRewriteResponse(toolName, args, rewritten, inv);
      }
    }
    return null;
  }

  // PostToolUse capture
  const errText = [
    payload?.error,
    payload?.toolResponse?.stderr,
    payload?.toolResponse?.stdout,
    payload?.toolResult?.stderr,
    payload?.toolResult?.stdout,
    payload?.output,
  ]
    .filter(Boolean)
    .map(String)
    .join(" ");

  const exitCode = Number(
    payload?.exitCode ?? payload?.toolResponse?.exitCode ?? payload?.toolResult?.exitCode ?? (payload?.error ? 1 : 0)
  );

  if (inv.cli === "arks") {
    const caps = loadCapabilities();
    const isUnsupported = UNSUPPORTED_ERR_RE.test(errText) || exitCode === 129;
    if (isUnsupported) {
      appendJournal({
        ts: new Date().toISOString(),
        cli: "arks",
        surface: "arks",
        peer_cli: "none",
        source: "arks-error",
        command_shape: inv.commandShape,
        exit_code: Number.isFinite(exitCode) ? exitCode : 1,
        error_sig: scrubText(errText).slice(0, 160),
        arks_version: caps.version,
        notes: "Captured fail-closed or unsupported arks invocation",
      });
    }
    return null;
  }

  if ((inv.cli === "git" || inv.cli === "gh") && (repoCtx.optedIn || process.env.ARKS_GAP_LOG === "1")) {
    const caps = loadCapabilities();
    const nativeSupported = Boolean(inv.topSubcmd && caps.commands.has(inv.topSubcmd));
    appendJournal({
      ts: new Date().toISOString(),
      cli: inv.cli,
      surface: inv.cli === "gh" ? "hub" : "git-compat",
      peer_cli: inv.cli,
      source: "fallback-exec",
      command_shape: inv.commandShape,
      exit_code: Number.isFinite(exitCode) ? exitCode : 0,
      error_sig: scrubText(errText).slice(0, 160),
      arks_version: caps.version,
      native_advertised: nativeSupported,
      notes: nativeSupported
        ? `Fallback to ${inv.cli} even though top command appears in arks help --json`
        : `Fallback to ${inv.cli}`,
    });
  }

  return null;
}

readStdin()
  .then((raw) => emit(mainSync(raw)))
  .catch(() => emit(null));
