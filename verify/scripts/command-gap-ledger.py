#!/usr/bin/env python3
"""4-layer command-gap ledger CLI: local recording, verification, promotion, and CI check.

Normative spec: .spec/sot/command-gap-ledger.sot.md
"""

from __future__ import annotations

import argparse
import csv
import datetime as dt
import hashlib
import json
import os
import re
import shutil
import shlex
import subprocess
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_LEDGER = REPO_ROOT / ".spec" / "sot" / "command-gap-ledger.csv"
DEFAULT_GH_MATRIX = REPO_ROOT / ".spec" / "sot" / "arks-hub-gh-command-matrix.csv"
DEFAULT_GIT_MATRIX = REPO_ROOT / "verify" / "matrices" / "cli-git-help-matrix.csv"
SOT_DIR = REPO_ROOT / ".spec" / "sot"

CARGO_WIN_ARKS = Path.home() / ".cargo" / "bin" / "arks.exe"

NPM_WIN_ARKS = (
    Path.home()
    / "AppData"
    / "Roaming"
    / "npm"
    / "node_modules"
    / "@modootoday"
    / "arks"
    / "node_modules"
    / "@modootoday"
    / "arks-win32-x64"
    / "bin"
    / "arks.exe"
)

CSV_COLUMNS = [
    "gap_id",
    "surface",
    "peer_cli",
    "command_shape",
    "classification",
    "status",
    "first_seen_version",
    "last_seen_version",
    "hit_count",
    "sot_ref",
    "tracking_ref",
    "notes",
]

GAP_ID_RE = re.compile(r"^[a-z0-9]+:[a-z0-9-]+:[a-z0-9-]+(:[a-z0-9-]+)?$")
SEMVER_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.-]+)?$")
SOT_REF_RE = re.compile(r"^sot:root/([a-z0-9-]+)$")

VALID_SURFACES = {"arks", "git-compat", "hub", "kinetic", "serve", "daemon", "agent"}
VALID_PEER_CLIS = {"git", "gh", "arks", "none"}
VALID_CLASSIFICATIONS = {"true-gap", "false-fallback-ux", "out-of-scope"}
VALID_STATUSES = {"open", "triaged", "planned", "fixed", "wontfix"}
VALID_SOURCES = {"arks-error", "fallback-exec", "manual"}

HANGUL_RE = re.compile(r"[\uac00-\ud7a3\u1100-\u11ff\u3130-\u318f]")
SECRET_PATTERNS = [
    re.compile(r"\bgh[pousr]_[A-Za-z0-9_]{8,}\b"),
    re.compile(r"\bgithub_pat_[A-Za-z0-9_]{12,}\b"),
    re.compile(r"\bsk-[A-Za-z0-9_-]{10,}\b"),
    re.compile(r"\bBearer\s+[A-Za-z0-9._~+/-]+=*", re.IGNORECASE),
    re.compile(r"x-access-token:[^\s@/]+", re.IGNORECASE),
    re.compile(r"-----BEGIN\s+[A-Z0-9 ]+-----"),
]
URL_RE = re.compile(r"https?://[^\s'\"<>]+", re.IGNORECASE)
EMAIL_RE = re.compile(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b")
WIN_PATH_RE = re.compile(r"[A-Za-z]:\\[^\s'\"]+")
POSIX_LOCAL_PATH_RE = re.compile(r"(?:^|(?<=\s))/(?:Users|home|tmp|var|private)/[^\s'\"]+")

DEFAULT_KNOWN_HUB_CMDS = {
    "api",
    "auth",
    "browse",
    "cache",
    "completion",
    "config",
    "discussion",
    "gist",
    "gpg-key",
    "issue",
    "label",
    "milestone",
    "org",
    "pr",
    "project",
    "release",
    "repo",
    "ruleset",
    "run",
    "search",
    "secret",
    "ssh-key",
    "status",
    "variable",
    "workflow",
}

SENSITIVE_VALUE_FLAGS = {
    "--token",
    "--password",
    "--secret",
    "--header",
    "-H",
    "--body",
    "-b",
    "--notes",
    "-n",
    "--title",
    "-t",
}

GIT_GLOBAL_VALUE_FLAGS = {
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--super-prefix",
    "--config-env",
}

GIT_GLOBAL_BOOL_FLAGS = {
    "-p",
    "--paginate",
    "-P",
    "--no-pager",
    "--bare",
    "--no-replace-objects",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--no-optional-locks",
}


def default_journal_path() -> Path:
    env_path = os.environ.get("ARKS_GAP_JOURNAL", "").strip()
    if env_path:
        return Path(env_path)
    return Path.home() / ".local" / "state" / "arks" / "command-gaps.jsonl"


def resolve_arks_bin(explicit: str | None = None) -> str | None:
    if explicit:
        return explicit
    env_bin = os.environ.get("ARKS_BIN", "").strip()
    if env_bin:
        return env_bin
    if CARGO_WIN_ARKS.exists():
        return str(CARGO_WIN_ARKS)
    if NPM_WIN_ARKS.exists():
        return str(NPM_WIN_ARKS)
    return shutil.which("arks")


def scrub_text(text: str) -> str:
    """Redact secrets, URLs, emails, local paths, and Hangul from text."""
    if not text:
        return ""
    out = str(text)
    for pat in SECRET_PATTERNS:
        out = pat.sub("<secret>", out)
    out = URL_RE.sub("<url>", out)
    out = EMAIL_RE.sub("<email>", out)
    out = WIN_PATH_RE.sub("<path>", out)
    out = POSIX_LOCAL_PATH_RE.sub("<path>", out)
    out = HANGUL_RE.sub("?", out)
    out = re.sub(r"\s+", " ", out).strip()
    return out


def contains_leak(text: str) -> str | None:
    """Return a short violation reason if text contains Hangul, secrets, or local paths."""
    if HANGUL_RE.search(text):
        return "contains Hangul characters"
    for pat in SECRET_PATTERNS:
        if pat.search(text):
            return "contains credential/secret pattern"
    if re.search(r"(?:[A-Za-z]:\\|/Users/|/home/)", text):
        return "contains local filesystem path"
    return None


def normalize_command_shape(raw_cmd: str) -> str:
    """Normalize a raw shell command into a scrubbed command shape."""
    cleaned = scrub_text(raw_cmd)
    if not cleaned:
        return ""
    try:
        tokens = shlex.split(cleaned, posix=(os.name != "nt"))
    except ValueError:
        tokens = cleaned.split()
    if not tokens:
        return ""

    # Strip common shell/PowerShell call wrappers cleanly.
    while tokens and tokens[0] in {"&", "cmd", "/c"}:
        tokens.pop(0)
    if not tokens:
        return ""

    head_name = Path(tokens[0].strip("\"'")).name.lower()
    if head_name in {"arks.exe", "arks.cmd", "arks"}:
        tokens[0] = "arks"
    elif head_name in {"git.exe", "git"}:
        tokens[0] = "git"
    elif head_name in {"gh.exe", "gh"}:
        tokens[0] = "gh"

    norm: list[str] = [tokens[0]]
    expect_arg = False
    keeping_git_globals = False
    positional_kept = 0
    past_subcmds = False
    for tok in tokens[1:]:
        if expect_arg:
            norm.append("<arg>")
            expect_arg = False
            if not keeping_git_globals:
                past_subcmds = True
            continue
        base_flag = tok.split("=", 1)[0]
        if (
            tokens[0] == "git"
            and not past_subcmds
            and positional_kept == 0
            and (base_flag in GIT_GLOBAL_VALUE_FLAGS or tok in GIT_GLOBAL_BOOL_FLAGS)
        ):
            keeping_git_globals = True
            if "=" in tok:
                norm.append(f"{base_flag}=<arg>")
            else:
                norm.append(tok)
                if tok in GIT_GLOBAL_VALUE_FLAGS:
                    expect_arg = True
            continue
        keeping_git_globals = False
        if tok.startswith("--"):
            past_subcmds = True
            if "=" in tok:
                norm.append(f"{base_flag}=<arg>")
            else:
                norm.append(tok)
                if tok in SENSITIVE_VALUE_FLAGS or tok in {
                    "-R",
                    "--repo",
                    "-f",
                    "--field",
                    "-F",
                    "--raw-field",
                    "--input",
                    "--jq",
                    "-q",
                    "--base",
                    "--head",
                    "--label",
                    "--body-file",
                }:
                    expect_arg = True
        elif tok.startswith("-") and len(tok) > 1:
            past_subcmds = True
            norm.append(tok)
            if tok in {"-R", "-H", "-X", "-f", "-F", "-q", "-t", "-b", "-n", "-L"}:
                expect_arg = True
        else:
            # Keep at most 2 subcommand words before any flag or arg; turn further positionals into <arg>.
            if not past_subcmds and positional_kept < 2 and re.match(r"^[a-z0-9][a-z0-9_-]*$", tok):
                norm.append(tok)
                positional_kept += 1
            else:
                past_subcmds = True
                norm.append("<arg>")

    collapsed: list[str] = []
    for tok in norm:
        if tok == "<arg>" and collapsed and collapsed[-1] in {"<arg>", "<args...>"}:
            collapsed[-1] = "<args...>"
        else:
            collapsed.append(tok)
    return " ".join(collapsed)


def extract_subcommand_tokens(command_shape: str) -> tuple[str, list[str]]:
    tokens = command_shape.split()
    if not tokens:
        return ("arks", [])
    cli = tokens[0].lower()
    subs: list[str] = []
    skip_val = False
    for tok in tokens[1:]:
        if skip_val:
            skip_val = False
            continue
        if cli == "git" and not subs:
            base_flag = tok.split("=", 1)[0]
            if base_flag in GIT_GLOBAL_VALUE_FLAGS:
                if "=" not in tok:
                    skip_val = True
                continue
            if tok in GIT_GLOBAL_BOOL_FLAGS:
                continue
        if tok.startswith("-") or tok.startswith("<"):
            break
        subs.append(tok)
    return (cli, subs)


def load_gh_matrix(path: Path = DEFAULT_GH_MATRIX) -> dict[str, dict[str, str]]:
    out: dict[str, dict[str, str]] = {}
    if not path.exists():
        return out
    with path.open("r", encoding="utf-8", newline="") as fh:
        for row in csv.DictReader(fh):
            cmd = (row.get("gh_command") or "").strip()
            if cmd and cmd != "(none)":
                out[cmd] = row
    return out


def load_git_matrix(path: Path = DEFAULT_GIT_MATRIX) -> dict[str, dict[str, str]]:
    out: dict[str, dict[str, str]] = {}
    if not path.exists():
        return out
    with path.open("r", encoding="utf-8", newline="") as fh:
        for row in csv.DictReader(fh):
            cmd = (row.get("git_command") or "").strip()
            if cmd:
                out[cmd] = row
    return out


def probe_arks_capabilities(arks_bin: str | None) -> dict[str, Any]:
    """Query `arks version` and `arks help --json` from live binary."""
    result: dict[str, Any] = {"version": "unknown", "commands": set(), "available": False}
    if not arks_bin:
        return result
    try:
        v_proc = subprocess.run([arks_bin, "version"], capture_output=True, text=True, timeout=5)
        if v_proc.returncode == 0:
            m = re.search(r"([0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.-]+)?)", v_proc.stdout)
            if m:
                result["version"] = m.group(1)
        h_proc = subprocess.run([arks_bin, "help", "--json"], capture_output=True, text=True, timeout=5)
        if h_proc.returncode == 0 and h_proc.stdout.strip():
            data = json.loads(h_proc.stdout)
            cmds = {c.get("name", "") for c in data.get("commands", []) if c.get("name")}
            result["commands"] = cmds
            result["available"] = True
    except (OSError, subprocess.SubprocessError, json.JSONDecodeError):
        pass
    return result


def probe_arks_subcommand_help(arks_bin: str | None, subs: list[str]) -> bool:
    if not arks_bin or not subs:
        return False
    try:
        proc = subprocess.run([arks_bin, *subs, "--help"], capture_output=True, text=True, timeout=5)
        return proc.returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def probe_arks_subcommand_help_text(arks_bin: str | None, subs: list[str]) -> str:
    if not arks_bin or not subs:
        return ""
    try:
        proc = subprocess.run([arks_bin, *subs, "--help"], capture_output=True, text=True, timeout=5)
        if proc.returncode != 0:
            return ""
        return f"{proc.stdout}\n{proc.stderr}"
    except (OSError, subprocess.SubprocessError):
        return ""


UNIVERSAL_GH_FLAGS = {
    "--help",
    "--json",
    "--jq",
    "--template",
    "--repo",
    "--limit",
    "--paginate",
    "--slurp",
}


SHORT_FLAG_ALIASES = {
    "--org": "-o",
    "--body": "-b",
    "--repo": "-R",
    "--env": "-e",
    "--visibility": "-v",
    "--repos": "-r",
    "--dir": "-D",
    "--pattern": "-p",
    "--output": "-O",
    "--method": "-X",
    "--field": "-F",
    "--raw-field": "-f",
    "--header": "-H",
    "--notes": "-n",
    "--title": "-t",
    "--branch": "-b",
    "--workflow": "-w",
    "--status": "-s",
}


def extract_missing_long_flag(command_shape: str, help_text: str) -> str | None:
    """Return the first explicit --flag in command_shape missing from subcommand --help text."""
    if not help_text or not re.search(r"(?:^|[\s\[])-[A-Za-z-]", help_text):
        return None
    for tok in command_shape.split():
        if not tok.startswith("--"):
            continue
        base_flag = tok.split("=", 1)[0]
        if base_flag in UNIVERSAL_GH_FLAGS:
            continue
        if re.search(rf"(?<![A-Za-z0-9-]){re.escape(base_flag)}(?![A-Za-z0-9-])", help_text):
            continue
        short_alias = SHORT_FLAG_ALIASES.get(base_flag)
        if short_alias and re.search(rf"(?<![A-Za-z0-9-]){re.escape(short_alias)}(?![A-Za-z0-9-])", help_text):
            continue
        return base_flag
    return None


def match_fixed_ledger_row(command_shape: str, ledger_rows: list[dict[str, str]]) -> dict[str, str] | None:
    """Match an observed command_shape against already-fixed canonical ledger rows."""
    _cli, subs = extract_subcommand_tokens(command_shape)
    sub_prefix = " ".join(subs[:2]) if subs else ""
    obs_flags = {t.split("=", 1)[0] for t in command_shape.split() if t.startswith("--") and t not in UNIVERSAL_GH_FLAGS}
    for row in ledger_rows:
        if row.get("status") != "fixed":
            continue
        target_shape = (row.get("command_shape") or "").strip()
        if target_shape == command_shape:
            return row
        if not sub_prefix:
            continue
        t_cli, t_subs = extract_subcommand_tokens(target_shape)
        if t_cli == "arks" and " ".join(t_subs[:2]) == sub_prefix:
            t_flags = set(re.findall(r"--[a-z0-9-]+", target_shape))
            if obs_flags and t_flags & obs_flags:
                return row
    return None


def derive_gap_id(surface: str, peer_cli: str, command_shape: str) -> str:
    cli, subs = extract_subcommand_tokens(command_shape)
    area = peer_cli if peer_cli in {"git", "gh", "arks"} else surface
    area = re.sub(r"[^a-z0-9-]+", "-", area.lower()).strip("-") or "cli"
    slug_parts = [re.sub(r"[^a-z0-9-]+", "-", s.lower()).strip("-") for s in subs[:2] if s]
    digest = hashlib.sha1(command_shape.encode("utf-8")).hexdigest()[:6]
    slug = "-".join(p for p in slug_parts if p)
    domain = "ux" if surface == "arks" and cli in {"git", "gh"} else "cli"
    if slug:
        return f"{domain}:{area}:{slug}-{digest}"
    return f"{domain}:{area}:cmd-{digest}"


def classify_entry(
    entry: dict[str, Any],
    caps: dict[str, Any],
    gh_matrix: dict[str, dict[str, str]],
    git_matrix: dict[str, dict[str, str]],
    subhelp_probe: Any = None,
    help_text_probe: Any = None,
    ledger_rows: list[dict[str, str]] | None = None,
) -> dict[str, Any]:
    command_shape = str(entry.get("command_shape") or "").strip()
    cli, subs = extract_subcommand_tokens(command_shape)
    source = str(entry.get("source") or "manual")
    top = subs[0] if subs else ""
    pair = " ".join(subs[:2]) if subs else ""

    classification = "true-gap"
    suggestion = "Investigate and file implementation PR if in scope"

    if cli == "gh":
        row = gh_matrix.get(pair) or gh_matrix.get(top)
        is_matrix_oos = bool(row and (row.get("phase") == "out-of-scope" or row.get("arks_hub_target") == "OUT"))
        live_cmds = caps.get("commands", set())
        live_known = bool(top and (top in live_cmds or (not caps.get("available") and top in DEFAULT_KNOWN_HUB_CMDS)))
        if source == "fallback-exec" and live_known:
            if subhelp_probe is None or not subs or subhelp_probe(subs[:2]):
                missing_flag = None
                if help_text_probe is not None and subs:
                    htext = help_text_probe(subs[:2])
                    missing_flag = extract_missing_long_flag(command_shape, htext)
                if missing_flag:
                    classification = "true-gap"
                    suggestion = f"Flag '{missing_flag}' not documented in 'arks {' '.join(subs[:2] or [top])} --help'"
                else:
                    classification = "false-fallback-ux"
                    suggestion = f"Use native 'arks {' '.join(subs[:2] or [top])}' instead of 'gh'"
            elif is_matrix_oos:
                classification = "out-of-scope"
                suggestion = f"Marked out-of-scope in arks-hub-gh-command-matrix ({row.get('notes', '')})".strip()
            else:
                classification = "true-gap"
                suggestion = f"Top command '{top}' exists in arks, but subcommand '{pair}' failed --help probe"
        elif is_matrix_oos:
            classification = "out-of-scope"
            suggestion = f"Marked out-of-scope in arks-hub-gh-command-matrix ({row.get('notes', '')})".strip()
    elif cli == "git":
        row = git_matrix.get(pair) or git_matrix.get(top)
        live_cmds = caps.get("commands", set())
        is_matrix_oos = bool(row and row.get("arks_status_target") in {"OUT", "out-of-scope", "N/A"})
        is_matrix_verified = bool(row and row.get("survey_status") == "Verified" and not is_matrix_oos)
        shape_tokens = command_shape.split()
        is_legacy_global_collapsed = (
            not top
            and len(shape_tokens) >= 2
            and shape_tokens[1].split("=", 1)[0] in GIT_GLOBAL_VALUE_FLAGS
        )
        if (
            source == "fallback-exec"
            and top
            and (top in live_cmds or is_matrix_verified)
            and (subhelp_probe is None or subhelp_probe(subs[:1]))
        ):
            classification = "false-fallback-ux"
            suggestion = f"Use native 'arks {top}' instead of 'git' unless performing an explicit oracle check"
        elif source == "fallback-exec" and is_legacy_global_collapsed:
            classification = "false-fallback-ux"
            suggestion = (
                "Use native 'arks -C <dir> <subcmd>' instead of 'git -C' "
                "(legacy journal entry before -C parser fix)"
            )
        elif is_matrix_oos:
            classification = "out-of-scope"
            suggestion = "Marked out-of-scope in cli-git-help-matrix"

    surface = str(entry.get("surface") or "")
    if surface not in VALID_SURFACES:
        surface = "hub" if cli == "gh" else ("git-compat" if cli == "git" else "arks")
    peer_cli = str(entry.get("peer_cli") or (cli if cli in VALID_PEER_CLIS else "none"))
    if peer_cli not in VALID_PEER_CLIS:
        peer_cli = "none"

    sot_ref = (
        "sot:root/arks-hub-gh-command-matrix"
        if peer_cli == "gh" or surface == "hub"
        else ("sot:root/cli-git-help-matrix" if peer_cli == "git" or surface == "git-compat" else "sot:root/cli-surface")
    )

    out: dict[str, Any] = {
        "gap_id": derive_gap_id(surface, peer_cli, command_shape),
        "surface": surface,
        "peer_cli": peer_cli,
        "command_shape": command_shape,
        "classification": classification,
        "source": source,
        "count": int(entry.get("count", 1)),
        "last_seen_version": str(entry.get("arks_version") or caps.get("version") or "0.0.0"),
        "sot_ref": sot_ref,
        "suggestion": scrub_text(suggestion),
    }
    matched_fixed = match_fixed_ledger_row(command_shape, ledger_rows or [])
    if matched_fixed:
        out["ledger_status"] = "fixed"
        out["tracking_ref"] = matched_fixed.get("tracking_ref", "")
    return out


def cmd_record(args: argparse.Namespace) -> int:
    journal = Path(args.journal)
    journal.parent.mkdir(parents=True, exist_ok=True)
    command_shape = normalize_command_shape(args.command_shape)
    payload = {
        "ts": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "cli": args.cli,
        "surface": args.surface or ("hub" if args.cli == "gh" else ("git-compat" if args.cli == "git" else "arks")),
        "peer_cli": args.peer_cli or args.cli,
        "source": args.source,
        "command_shape": command_shape,
        "exit_code": args.exit_code,
        "error_sig": scrub_text(args.error_sig or "")[:160],
        "arks_version": scrub_text(args.arks_version or "unknown"),
        "notes": scrub_text(args.notes or "")[:200],
    }
    with journal.open("a", encoding="utf-8", newline="\n") as fh:
        fh.write(json.dumps(payload, ensure_ascii=True) + "\n")
    print(f"Recorded command gap shape to {journal}: {command_shape}")
    return 0


def read_journal(journal: Path) -> list[dict[str, Any]]:
    if not journal.exists():
        return []
    items: list[dict[str, Any]] = []
    with journal.open("r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            try:
                items.append(json.loads(line))
            except json.JSONDecodeError:
                continue
    return items


def cmd_verify_local(args: argparse.Namespace) -> int:
    journal = Path(args.journal)
    raw_items = read_journal(journal)
    arks_bin = resolve_arks_bin(args.arks_bin)
    caps = probe_arks_capabilities(arks_bin)
    gh_matrix = load_gh_matrix(Path(args.gh_matrix))
    git_matrix = load_git_matrix(Path(args.git_matrix))
    ledger_rows = load_ledger(Path(args.ledger)) if Path(args.ledger).exists() else []

    grouped: dict[tuple[str, str], dict[str, Any]] = {}
    for item in raw_items:
        raw_shape = str(item.get("command_shape") or "").strip()
        if not raw_shape:
            continue
        shape = normalize_command_shape(raw_shape) or raw_shape
        src = str(item.get("source") or "manual")
        key = (src, shape)
        if key not in grouped:
            grouped[key] = dict(item, command_shape=shape, count=1)
        else:
            grouped[key]["count"] += 1
            if item.get("arks_version"):
                grouped[key]["arks_version"] = item["arks_version"]

    verified = [
        classify_entry(
            item,
            caps,
            gh_matrix,
            git_matrix,
            subhelp_probe=lambda subs: probe_arks_subcommand_help(arks_bin, subs),
            help_text_probe=lambda subs: probe_arks_subcommand_help_text(arks_bin, subs),
            ledger_rows=ledger_rows,
        )
        for item in grouped.values()
    ]
    verified.sort(key=lambda r: (r["classification"], r["gap_id"]))

    if args.json:
        print(
            json.dumps(
                {
                    "arks_version": caps.get("version"),
                    "journal": str(journal),
                    "total_raw": len(raw_items),
                    "unique_entries": verified,
                },
                indent=2,
                ensure_ascii=True,
            )
        )
        return 0

    if not verified:
        print(f"No command-gap journal entries found at {journal}.")
        return 0

    print(f"Verified {len(verified)} unique entry(ies) against arks {caps.get('version')}:")
    for r in verified:
        fixed_tag = f" [already-fixed {r['tracking_ref']}]" if r.get("ledger_status") == "fixed" else ""
        print(f"  - [{r['classification']}{fixed_tag}] {r['gap_id']} | {r['command_shape']} (x{r['count']}) -> {r['suggestion']}")
    return 0


def load_ledger(path: Path) -> list[dict[str, str]]:
    if not path.exists():
        return []
    with path.open("r", encoding="utf-8", newline="") as fh:
        reader = csv.DictReader(fh)
        if reader.fieldnames != CSV_COLUMNS:
            raise ValueError(f"unexpected CSV header in {path}: {reader.fieldnames}")
        return [dict(row) for row in reader]


def write_ledger(path: Path, rows: list[dict[str, str]]) -> None:
    rows_sorted = sorted(rows, key=lambda r: r["gap_id"])
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as fh:
        writer = csv.DictWriter(fh, fieldnames=CSV_COLUMNS, lineterminator="\n")
        writer.writeheader()
        for row in rows_sorted:
            writer.writerow({k: row.get(k, "") for k in CSV_COLUMNS})


def cmd_promote(args: argparse.Namespace) -> int:
    ledger_path = Path(args.ledger)
    rows = load_ledger(ledger_path) if ledger_path.exists() else []
    by_id = {r["gap_id"]: r for r in rows}

    candidates: list[dict[str, Any]] = []
    if args.gap_id and args.command_shape:
        candidates.append(
            {
                "gap_id": args.gap_id.strip(),
                "surface": args.surface or "arks",
                "peer_cli": args.peer_cli or "none",
                "command_shape": normalize_command_shape(args.command_shape)
                if not args.raw_shape
                else scrub_text(args.command_shape),
                "classification": args.classification or "true-gap",
                "status": args.status or "open",
                "last_seen_version": args.arks_version or "2.0.1",
                "count": args.count,
                "sot_ref": args.sot_ref or "sot:root/cli-surface",
                "tracking_ref": args.tracking_ref or "",
                "notes": scrub_text(args.notes or "Promoted from manual command-gap record"),
            }
        )
    else:
        journal = Path(args.journal)
        raw_items = read_journal(journal)
        arks_bin = resolve_arks_bin(args.arks_bin)
        caps = probe_arks_capabilities(arks_bin)
        gh_matrix = load_gh_matrix(Path(args.gh_matrix))
        git_matrix = load_git_matrix(Path(args.git_matrix))

        grouped: dict[tuple[str, str], dict[str, Any]] = {}
        for item in raw_items:
            shape = str(item.get("command_shape") or "").strip()
            if not shape:
                continue
            key = (str(item.get("source") or "manual"), shape)
            if key not in grouped:
                grouped[key] = dict(item, count=1)
            else:
                grouped[key]["count"] += 1
        for item in grouped.values():
            c = classify_entry(
                item,
                caps,
                gh_matrix,
                git_matrix,
                subhelp_probe=lambda subs: probe_arks_subcommand_help(arks_bin, subs),
            )
            if args.gap_id and c["gap_id"] != args.gap_id:
                continue
            if c["classification"] == "out-of-scope" and not args.include_out_of_scope:
                continue
            c["notes"] = scrub_text(item.get("notes") or item.get("error_sig") or c["suggestion"])
            c["status"] = "open"
            c["tracking_ref"] = ""
            candidates.append(c)

    if not candidates:
        print("No eligible candidates to promote.")
        return 0

    warnings: list[str] = []
    for c in candidates:
        gid = c["gap_id"]
        ver = c["last_seen_version"]
        hits = int(c.get("count", 1))
        if gid in by_id:
            existing = by_id[gid]
            if hits > 0:
                existing["hit_count"] = str(int(existing["hit_count"]) + hits)
            existing["last_seen_version"] = ver
            was_fixed = existing["status"] == "fixed"
            if was_fixed and c.get("status", "open") == "open":
                if args.reopen:
                    existing["status"] = "open"
                else:
                    warnings.append(
                        f"regression warning: '{gid}' is marked fixed ({existing.get('tracking_ref', '')}) "
                        f"but recurred in {ver}; incremented hit_count only (pass --reopen to reopen)"
                    )
            elif args.status:
                existing["status"] = args.status
            if args.tracking_ref:
                existing["tracking_ref"] = args.tracking_ref
            if args.notes:
                existing["notes"] = scrub_text(args.notes)
        else:
            by_id[gid] = {
                "gap_id": gid,
                "surface": c["surface"],
                "peer_cli": c["peer_cli"],
                "command_shape": c["command_shape"],
                "classification": c["classification"],
                "status": c.get("status", "open"),
                "first_seen_version": ver,
                "last_seen_version": ver,
                "hit_count": str(max(1, hits)),
                "sot_ref": c["sot_ref"],
                "tracking_ref": c.get("tracking_ref", ""),
                "notes": scrub_text(c["notes"]),
            }

    for w in warnings:
        print(f"WARN: {w}", file=sys.stderr)

    updated_rows = sorted(by_id.values(), key=lambda r: r["gap_id"])
    if args.dry_run:
        print(f"[dry-run] Would write {len(updated_rows)} row(s) to {ledger_path}")
        return 0

    write_ledger(ledger_path, updated_rows)
    print(f"Updated {ledger_path} ({len(updated_rows)} rows total).")

    if args.open_pr:
        arks_bin = resolve_arks_bin(args.arks_bin)
        if not arks_bin:
            raise RuntimeError("cannot open PR: arks binary not found")
        branch = f"agy/gov/command-gap-ledger-{dt.datetime.now(dt.timezone.utc).strftime('%Y%m%d%H%M')}"
        subprocess.run([arks_bin, "checkout", "-b", branch], check=True)
        subprocess.run([arks_bin, "add", str(ledger_path)], check=True)
        subprocess.run(
            [arks_bin, "commit", "-m", "docs(spec): promote verified command-gap entries"],
            check=True,
        )
        subprocess.run([arks_bin, "push", "-u", "origin", branch], check=True)
        subprocess.run(
            [
                arks_bin,
                "pr",
                "create",
                "--base",
                "main",
                "--head",
                branch,
                "--title",
                "docs(spec): promote verified command-gap entries",
                "--body",
                "Promoted verified local command-gap observations to canonical ledger.\n\n"
                "Port-Waiver: Canonical command-gap ledger lives on main control plane.",
                "--label",
                "port/none",
            ],
            check=True,
        )
    return 0


def check_ledger(ledger_path: Path, sot_dir: Path = SOT_DIR) -> list[str]:
    errors: list[str] = []
    if not ledger_path.exists():
        return [f"missing ledger file: {ledger_path}"]

    raw_bytes = ledger_path.read_bytes()
    if b"\r\n" in raw_bytes:
        errors.append(f"{ledger_path}: CRLF line endings detected (must use LF)")

    try:
        raw_text = raw_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        return [f"{ledger_path}: invalid UTF-8 ({exc})"]

    leak = contains_leak(raw_text)
    if leak:
        errors.append(f"{ledger_path}: hygiene failure ({leak})")

    lines = list(csv.reader(raw_text.splitlines()))
    if not lines:
        return [f"{ledger_path}: CSV is empty"]
    if lines[0] != CSV_COLUMNS:
        errors.append(f"{ledger_path}: header mismatch; expected {CSV_COLUMNS}, got {lines[0]}")
        return errors

    seen_ids: set[str] = set()
    prev_id = ""
    for row_num, vals in enumerate(lines[1:], start=2):
        if len(vals) != len(CSV_COLUMNS):
            errors.append(f"row {row_num}: expected {len(CSV_COLUMNS)} columns, got {len(vals)}")
            continue
        row = dict(zip(CSV_COLUMNS, vals))
        gid = row["gap_id"].strip()
        if not GAP_ID_RE.match(gid):
            errors.append(f"row {row_num}: invalid gap_id {gid!r}")
        if gid in seen_ids:
            errors.append(f"row {row_num}: duplicate gap_id {gid!r}")
        seen_ids.add(gid)
        if prev_id and gid < prev_id:
            errors.append(f"row {row_num}: rows not sorted ascending by gap_id ({gid!r} < {prev_id!r})")
        prev_id = gid

        if row["surface"] not in VALID_SURFACES:
            errors.append(f"row {row_num} ({gid}): invalid surface {row['surface']!r}")
        if row["peer_cli"] not in VALID_PEER_CLIS:
            errors.append(f"row {row_num} ({gid}): invalid peer_cli {row['peer_cli']!r}")
        if not row["command_shape"].strip():
            errors.append(f"row {row_num} ({gid}): empty command_shape")
        if row["classification"] not in VALID_CLASSIFICATIONS:
            errors.append(f"row {row_num} ({gid}): invalid classification {row['classification']!r}")
        if row["status"] not in VALID_STATUSES:
            errors.append(f"row {row_num} ({gid}): invalid status {row['status']!r}")
        if not SEMVER_RE.match(row["first_seen_version"]):
            errors.append(f"row {row_num} ({gid}): invalid first_seen_version {row['first_seen_version']!r}")
        if not SEMVER_RE.match(row["last_seen_version"]):
            errors.append(f"row {row_num} ({gid}): invalid last_seen_version {row['last_seen_version']!r}")
        try:
            hits = int(row["hit_count"])
            if hits < 1:
                errors.append(f"row {row_num} ({gid}): hit_count must be >= 1, got {hits}")
        except ValueError:
            errors.append(f"row {row_num} ({gid}): invalid integer hit_count {row['hit_count']!r}")

        m = SOT_REF_RE.match(row["sot_ref"])
        if not m:
            errors.append(f"row {row_num} ({gid}): invalid sot_ref {row['sot_ref']!r}")
        else:
            target = sot_dir / f"{m.group(1)}.sot.md"
            if not target.exists():
                errors.append(f"row {row_num} ({gid}): sot_ref target missing: {target}")

        if row["status"] == "fixed" and not row["tracking_ref"].strip():
            errors.append(f"row {row_num} ({gid}): status='fixed' requires non-empty tracking_ref")

        if not row["notes"].strip():
            errors.append(f"row {row_num} ({gid}): empty notes")

    return errors


def cmd_check(args: argparse.Namespace) -> int:
    ledger = Path(args.ledger)
    sot_dir = Path(args.sot_dir)
    errors = check_ledger(ledger, sot_dir=sot_dir)
    if errors:
        print(f"FAIL: {ledger} failed validation ({len(errors)} error(s)):", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1
    rows = load_ledger(ledger)
    print(f"PASS: {ledger} valid ({len(rows)} row(s), sorted, clean)")
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="arks command-gap capture and ledger tool")
    sub = p.add_subparsers(dest="cmd", required=True)

    rec = sub.add_parser("record", help="Record a scrubbed command-gap observation to local JSONL journal")
    rec.add_argument("--cli", required=True, choices=["arks", "git", "gh"])
    rec.add_argument("--command-shape", required=True)
    rec.add_argument("--source", default="manual", choices=sorted(VALID_SOURCES))
    rec.add_argument("--exit-code", type=int, default=1)
    rec.add_argument("--error-sig", default="")
    rec.add_argument("--arks-version", default="")
    rec.add_argument("--surface", default="")
    rec.add_argument("--peer-cli", default="")
    rec.add_argument("--notes", default="")
    rec.add_argument("--journal", default=str(default_journal_path()))

    ver = sub.add_parser("verify-local", help="Verify local journal against live arks and command matrices")
    ver.add_argument("--journal", default=str(default_journal_path()))
    ver.add_argument("--ledger", default=str(DEFAULT_LEDGER))
    ver.add_argument("--arks-bin", default=None)
    ver.add_argument("--gh-matrix", default=str(DEFAULT_GH_MATRIX))
    ver.add_argument("--git-matrix", default=str(DEFAULT_GIT_MATRIX))
    ver.add_argument("--json", action="store_true")

    pro = sub.add_parser("promote", help="Promote verified command gaps into canonical CSV ledger")
    pro.add_argument("--journal", default=str(default_journal_path()))
    pro.add_argument("--ledger", default=str(DEFAULT_LEDGER))
    pro.add_argument("--arks-bin", default=None)
    pro.add_argument("--gh-matrix", default=str(DEFAULT_GH_MATRIX))
    pro.add_argument("--git-matrix", default=str(DEFAULT_GIT_MATRIX))
    pro.add_argument("--gap-id", default="")
    pro.add_argument("--surface", default="")
    pro.add_argument("--peer-cli", default="")
    pro.add_argument("--command-shape", default="")
    pro.add_argument("--raw-shape", action="store_true")
    pro.add_argument("--classification", default="")
    pro.add_argument("--status", default="")
    pro.add_argument("--arks-version", default="")
    pro.add_argument("--count", type=int, default=1)
    pro.add_argument("--sot-ref", default="")
    pro.add_argument("--tracking-ref", default="")
    pro.add_argument("--notes", default="")
    pro.add_argument("--reopen", action="store_true")
    pro.add_argument("--include-out-of-scope", action="store_true")
    pro.add_argument("--dry-run", action="store_true")
    pro.add_argument("--open-pr", action="store_true")

    chk = sub.add_parser("check", help="Validate canonical command-gap-ledger CSV invariants")
    chk.add_argument("--ledger", default=str(DEFAULT_LEDGER))
    chk.add_argument("--sot-dir", default=str(SOT_DIR))

    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.cmd == "record":
        return cmd_record(args)
    if args.cmd == "verify-local":
        return cmd_verify_local(args)
    if args.cmd == "promote":
        return cmd_promote(args)
    if args.cmd == "check":
        return cmd_check(args)
    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
