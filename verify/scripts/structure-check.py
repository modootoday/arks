#!/usr/bin/env python3
"""Structure check: a committed baseline of structure violations that may only shrink.

Rules: `.spec/sot/structural-conventions.sot.md` section 10. Decision:
`.spec/adr/20261222050535-single-owner-structure-and-symmetry-between-release-lines.adr.md`.

Measured over `crates/*/src/**/*.rs`, test code left out:

  file        lines of a file, limit 1000, recorded in steps of 50
  function    lines of a function, limit 150, recorded in steps of 50
  duplicate   lines of a file inside a run of 100 equal tokens that occurs more
              than once, recorded in steps of 10
  dependency  an edge to an outer ring, or a crate without a ring in
              `.spec/sot/crate-architecture.sot.md`
  name        a catch-all module name (`util`, `common`, `misc`, `shared`, `helpers`)

A new or grown violation fails, and so does a baseline row that no longer matches.
With `--base`, the baseline is also compared with the one of the base, so that a row
cannot be added or raised by editing the file; moved code is accepted. A mismatch
that the base already has is reported and does not fail.

A row may be raised where shortening is not worth it, for example for a renamed long
function or a small fix in one. The pull request body then has a line with the reason,
and the reviewer agrees:

  Structure-Raise: <kind> <item>: <reason>

The check reads it from the environment variable PR_BODY.

Not seen here, and left to the review:
  - long code without `cfg(test)` in a file that is named like a test file
  - code outside of `crates/*/src`, and what `include!` brings in
  - bodies inside of `macro_rules!`
  - a dependency under another name in the root `Cargo.toml`
  - a change of this script or of the ring table
  - an unrelated long file or function that is taken for a moved one

Usage:
  python3 -I verify/scripts/structure-check.py --base origin/v2.0
  python3 -I verify/scripts/structure-check.py --base origin/v2.0 --update

Standard library only. Python 3.11 or later (`tomllib`).
"""

from __future__ import annotations

import argparse
import collections
import os
import pathlib
import re
import subprocess
import sys
import tomllib
from typing import Iterable, NamedTuple

BASELINE = "verify/baselines/structure.tsv"
RING_TABLE = ".spec/sot/crate-architecture.sot.md"
SCRIPT = "verify/scripts/structure-check.py"

FILE_LIMIT = 1000
FUNCTION_LIMIT = 150
LENGTH_STEP = 50
DUPLICATE_TOKENS = 100
DUPLICATE_STEP = 10

KINDS = ("dependency", "duplicate", "file", "function", "name")
HEADER = (
    "# Structure baseline: kind, item, number. Complete tool output; rows may only shrink.\n"
    f"# Written by: python3 -I {SCRIPT} --update\n"
)

Row = tuple[str, str]
Rows = dict[Row, int]

TOKEN_RE = re.compile(
    r"""
    (?P<comment>//[^\n]*|/\*)
  | (?P<raw>(?:b|c)?r(?P<hashes>\#*)"(?:.|\n)*?"(?P=hashes))
  | (?P<string>[bc]?"(?:\\(?:.|\n)|[^"\\])*")
  | (?P<char>b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[^}]*\}|.)|[^'\\\n])')
  | (?P<lifetime>'[A-Za-z_]\w*)
  | (?P<word>(?:r\#)?\w+)
  | (?P<punct>\S)
    """,
    re.VERBOSE,
)
BLOCK_COMMENT_RE = re.compile(r"/\*|\*/")
TEST_PATH_RE = re.compile(r"/tests/|/tests?\.rs$|_tests?\.rs$")
CATCH_ALL_RE = re.compile(r"(?:.*_)?(?:utils?|common|misc|shared|helpers?)")
RAISE_RE = re.compile(r"(?m)^\s*Structure-Raise:\s*(\w+)\s+(\S.*?):\s+(\S.*)$")
RING_ROW_RE = re.compile(r"^\| `(arks[a-z-]*)` \| (\d+)\b", re.MULTILINE)


class Token(NamedTuple):
    text: str
    line: int
    is_word: bool


class Function(NamedTuple):
    name: str
    start: int
    end: int


class Scan(NamedTuple):
    """One source file: its tokens, functions, test line ranges and test modules."""

    lines: int
    tokens: list[Token]
    functions: list[Function]
    tests: list[tuple[int, int]]
    test_modules: list[str]


class Tree(NamedTuple):
    """The files the check reads, from the working tree or from a commit."""

    sources: dict[str, str]
    manifests: dict[str, str]
    ring_table: str
    baseline: str | None


class Measure(NamedTuple):
    rows: Rows
    windows: collections.Counter[int]
    file_windows: dict[str, set[int]]
    paths: set[str]


# ---------------------------------------------------------------- scanning --


def tokenize(text: str) -> list[Token]:
    tokens: list[Token] = []
    pos, line = 0, 1
    while m := TOKEN_RE.search(text, pos):
        line += text.count("\n", pos, m.start())
        end = m.end()
        if m.group("comment") == "/*":  # nested block comment
            depth = 1
            while depth:
                n = BLOCK_COMMENT_RE.search(text, end)
                if n is None:
                    end = len(text)
                    break
                depth += 1 if n.group() == "/*" else -1
                end = n.end()
        elif m.group("comment") is None:
            tokens.append(Token(sys.intern(m.group()), line, m.group("word") is not None))
        line += text.count("\n", m.start(), end)
        pos = end
    return tokens


def attribute_end(tokens: list[Token], i: int) -> int:
    """Index after the attribute that starts at `i` (`#[...]` or `#![...]`)."""
    depth = 0
    while i < len(tokens):
        if tokens[i].text == "[":
            depth += 1
        elif tokens[i].text == "]":
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    return i


def is_test_attribute(texts: list[str]) -> bool:
    if texts[:1] == ["#"] and texts[1:] in (["[", "test", "]"], ["[", "cfg", "(", "test", ")", "]"]):
        return True
    return texts[:7] == ["#", "[", "cfg", "(", "all", "(", "test"]


ITEM_WORDS = frozenset(
    "async const enum extern fn impl macro_rules mod static struct trait type union unsafe use".split()
)


def element_end(tokens: list[Token], i: int) -> int | None:
    """For a field, enum variant, match arm or statement at `i`: the index of its last token.

    `None` when an item starts at `i`; an item ends at its own semicolon or brace.
    """
    while i < len(tokens) and tokens[i].text == "#":
        i = attribute_end(tokens, i)
    first = i
    if i < len(tokens) and tokens[i].text == "pub":
        i += 1
        if i < len(tokens) and tokens[i].text == "(":
            while tokens[i].text != ")":
                i += 1
            i += 1
    if i < len(tokens) and tokens[i].text in ITEM_WORDS:
        return None
    depth, i = 0, first
    while i < len(tokens):
        text = tokens[i].text
        if text in ("(", "[", "{"):
            depth += 1
        elif text in (")", "]", "}"):
            if depth == 0:  # the end of what encloses it
                return i - 1
            depth -= 1
            following = tokens[i + 1].text if i + 1 < len(tokens) else ""
            if text == "}" and depth == 0 and following not in (",", ";", ".", "?", "else"):
                return i
        elif text in (",", ";") and depth == 0:
            return i
        i += 1
    return len(tokens) - 1


def scan(text: str) -> Scan:
    tokens = tokenize(text)
    functions: list[Function] = []
    tests: list[tuple[int, int]] = []
    test_modules: list[str] = []
    # Open braces: (scope name or None, function name or None, first line, test start or None).
    stack: list[tuple[str | None, str | None, int, int | None]] = []
    brackets = 0
    test_from: int | None = None
    function: tuple[str, int, int] | None = None  # name, line, bracket depth
    scope: tuple[list[str], int] | None = None  # header words of an impl/trait/mod, depth
    i = 0
    while i < len(tokens):
        text_, line, is_word = tokens[i]
        if text_ == "#" and i + 1 < len(tokens) and tokens[i + 1].text in ("[", "!"):
            end = attribute_end(tokens, i)
            if test_from is None and is_test_attribute([t.text for t in tokens[i:end]]):
                last = element_end(tokens, end)
                if last is None:
                    test_from = line
                else:
                    tests.append((line, tokens[last].line))
            i = end
            continue
        if text_ in ("(", "["):
            brackets += 1
        elif text_ in (")", "]"):
            brackets -= 1
        elif text_ == "fn" and i + 1 < len(tokens) and tokens[i + 1].is_word:
            function = (tokens[i + 1].text, line, brackets)
            scope = None
        elif text_ in ("impl", "trait", "mod") and function is None and scope is None:
            scope = ([] if text_ == "impl" else [text_], brackets)
        elif text_ == ";" and (function is None or brackets == function[2]):
            if scope is not None and scope[0][:1] == ["mod"] and test_from is not None:
                test_modules.append(scope[0][-1])
            function = scope = None
            test_from = None
        elif text_ == "{":
            if function is not None and brackets == function[2]:
                stack.append((None, function[0], function[1], test_from))
                function = None
            elif scope is not None:
                words = scope[0][1:] if scope[0][:1] in (["mod"], ["trait"]) else scope[0]
                stack.append(("".join(words), None, line, test_from))
                scope = None
            else:
                stack.append((None, None, line, test_from))
            test_from = None
        elif text_ == "}" and stack:
            _, name, start, test = stack.pop()
            if name is not None:
                outer = [s[0] or s[1] for s in stack if s[0] or s[1]]
                functions.append(Function("::".join([*outer, name]), start, line))
            if test is not None:
                tests.append((test, line))
        elif scope is not None:
            scope[0].append(f" {text_} " if text_ in ("for", "where", "dyn", "as") else text_)
        i += 1
    return Scan(text.count("\n") + (not text.endswith("\n") and bool(text)), tokens, functions, tests, test_modules)


# --------------------------------------------------------------- measuring --


def step(value: int, size: int) -> int:
    return -(-value // size) * size


def module_directory(path: str) -> str:
    parent, name = path.rsplit("/", 1)
    return parent if name in ("lib.rs", "main.rs", "mod.rs") else f"{parent}/{name[:-3]}"


def module_key(path: str) -> str:
    return path[: -len("/mod.rs")] if path.endswith("/mod.rs") else path.removesuffix(".rs")


def workspace_edges(manifests: dict[str, str]) -> list[tuple[str, str]]:
    """Dependencies between workspace crates, without dev-dependencies."""
    parsed = [tomllib.loads(text) for text in manifests.values()]
    names = {m["package"]["name"] for m in parsed if "package" in m}
    edges: set[tuple[str, str]] = {(n, "") for n in names}
    for m in parsed:
        if "package" not in m:
            continue
        for table in [m, *m.get("target", {}).values()]:
            for section in ("dependencies", "build-dependencies"):
                for key, spec in table.get(section, {}).items():
                    dep = spec.get("package", key) if isinstance(spec, dict) else key
                    if dep in names:
                        edges.add((m["package"]["name"], dep))
    return sorted(edges)


def measure(tree: Tree, cache: dict[str, Scan]) -> Measure:
    scans: dict[str, Scan] = {}
    for path, text in tree.sources.items():
        if text not in cache:
            cache[text] = scan(text)
        scans[path] = cache[text]

    test_roots = {
        f"{module_directory(p)}/{name}" for p, s in scans.items() for name in s.test_modules
    }

    def is_test_file(path: str) -> bool:
        if TEST_PATH_RE.search(path):
            return True
        return any(path == f"{r}.rs" or path.startswith(f"{r}/") for r in test_roots)

    rows: Rows = {}
    windows: collections.Counter[int] = collections.Counter()
    file_windows: dict[str, list[tuple[int, int, int]]] = {}
    for path, s in sorted(scans.items()):
        crate, _, inner = module_key(path).partition("/src/")
        parts = inner.split("/")
        for i, part in enumerate(parts, 1):
            if CATCH_ALL_RE.fullmatch(part):
                rows["name", f"{crate}/src/{'/'.join(parts[:i])}"] = 1
        if is_test_file(path):
            continue
        test_lines: set[int] = set()
        for a, b in s.tests:
            test_lines.update(range(a, b + 1))
        if (n := s.lines - len(test_lines)) > FILE_LIMIT:
            rows["file", path] = step(n, LENGTH_STEP)
        by_name: dict[str, list[int]] = collections.defaultdict(list)
        for f in s.functions:
            if f.start not in test_lines and (n := f.end - f.start + 1) > FUNCTION_LIMIT:
                by_name[f.name].append(step(n, LENGTH_STEP))
        for name, sizes in by_name.items():
            for k, n in enumerate(sorted(sizes, reverse=True), 1):
                rows["function", f"{path}::{name}" + (f"#{k}" if k > 1 else "")] = n
        code = [t for t in s.tokens if t.line not in test_lines]
        texts = [t.text for t in code]
        found = [
            (hash(tuple(texts[i : i + DUPLICATE_TOKENS])), code[i].line, code[i + DUPLICATE_TOKENS - 1].line)
            for i in range(len(code) - DUPLICATE_TOKENS + 1)
        ]
        file_windows[path] = found
        windows.update(w for w, _, _ in found)

    for path, found in file_windows.items():
        lines: set[int] = set()
        last = 0
        for w, a, b in found:
            if windows[w] > 1:
                lines.update(range(max(a, last), b + 1))
                last = b
        if lines:
            rows["duplicate", path] = step(len(lines), DUPLICATE_STEP)

    rings = {name: int(ring) for name, ring in RING_ROW_RE.findall(tree.ring_table)}
    for crate, dep in workspace_edges(tree.manifests):
        if crate not in rings:
            rows["dependency", f"{crate} has no ring"] = 1
        elif dep in rings and rings[dep] > rings[crate]:
            rows["dependency", f"{crate} -> {dep}"] = 1

    return Measure(
        rows, windows, {p: {w for w, _, _ in f} for p, f in file_windows.items()}, set(scans)
    )


# ---------------------------------------------------------------- baseline --


def format_baseline(rows: Rows) -> str:
    return HEADER + "".join(f"{k}\t{item}\t{n}\n" for (k, item), n in sorted(rows.items()))


def parse_baseline(text: str) -> Rows:
    rows: Rows = {}
    for number, line in enumerate(text.splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) != 3 or parts[0] not in KINDS or not parts[2].isdigit():
            raise ValueError(f"{BASELINE}:{number}: expected `kind<TAB>item<TAB>number`")
        rows[parts[0], parts[1]] = int(parts[2])
    return rows


def last_name(kind: str, item: str) -> str:
    name = item.rsplit("::", 1)[-1] if kind == "function" else item.rsplit("/", 1)[-1]
    return name.split("#", 1)[0]


def moved_rows(head: Measure, base: Measure) -> set[Row]:
    """Rows of `head` above their value in `base` that only come from moved code."""
    moved: set[Row] = set()
    raised = [r for r, n in head.rows.items() if n > base.rows.get(r, 0)]
    # A function or module keeps its name: pair it with one that is gone.
    gone: dict[tuple[str, str], list[int]] = collections.defaultdict(list)
    for row, n in base.rows.items():
        if row not in head.rows:
            gone[row[0], last_name(*row)].append(n)
    # A renamed or split file: the parts together are not longer than the old file.
    budget = sum(
        n for (kind, item), n in base.rows.items() if kind == "file" and item not in head.paths
    )
    for row in sorted(raised, key=lambda r: -head.rows[r]):
        kind, item = row
        n = head.rows[row]
        if kind in ("function", "name"):
            sizes = gone[kind, last_name(kind, item)]
            fit = min((s for s in sizes if s >= n), default=None)
            if fit is not None:
                sizes.remove(fit)
                moved.add(row)
        elif kind == "file" and item not in base.paths and n <= budget:
            budget -= n
            moved.add(row)
        elif kind == "duplicate" and all(
            head.windows[w] <= max(1, base.windows[w]) for w in head.file_windows[item]
        ):
            moved.add(row)
    return moved


ADVICE = {
    "file": f"is over {FILE_LIMIT} lines: move a part into a module of its own.",
    "function": f"is over {FUNCTION_LIMIT} lines: split it.",
    "duplicate": f"repeats a run of {DUPLICATE_TOKENS} tokens: use the code that is there already.",
    "dependency": f"breaks the ring order: see the crate table in {RING_TABLE}.",
    "name": "is a catch-all name: name the module after what it does.",
}


def compare(
    head: Measure,
    baseline: Rows,
    base: Measure | None,
    base_baseline: Rows | None,
    raised: set[Row] | None = frozenset(),
) -> tuple[list[str], list[str], bool]:
    """Failures, notices, and whether `--update` settles every failure.

    `raised` holds the rows with a stated reason to grow; `None` accepts every row.
    """
    failures: list[str] = []
    notices: list[str] = []
    update_is_enough = True
    moved = moved_rows(head, base) if base is not None else set()
    for row in sorted(set(head.rows) | set(baseline)):
        kind, item = row
        now, listed = head.rows.get(row, 0), baseline.get(row, 0)
        before = base.rows.get(row, 0) if base is not None else None
        allowed = base_baseline.get(row, 0) if base_baseline is not None else listed
        same_as_base = before == now and listed == allowed
        if now > listed:
            text = f"{kind}: {item} {ADVICE[kind]} Now {now}, baseline {listed or 'none'}."
            if same_as_base:
                notices.append(f"already so in the base: {text}")
            elif row in moved:
                failures.append(f"{kind}: {item} was moved: record its new place.")
            elif raised is None or row in raised:
                failures.append(f"{kind}: {item} grows with a reason: record it.")
            else:
                failures.append(text)
                update_is_enough = False
        elif now < listed:
            text = f"{kind}: {item} has shrunk to {now or 'nothing'}, baseline {listed}: record it."
            if same_as_base:
                notices.append(f"already so in the base: {text}")
            else:
                failures.append(text)
        elif listed > allowed and row not in moved and (before or 0) < listed:
            if raised is None or row in raised:
                notices.append(f"{kind}: {item} is raised from {allowed or 'none'} to {listed}.")
                continue
            failures.append(
                f"{kind}: {item} {ADVICE[kind]} The baseline may not be raised "
                f"without a reason ({allowed or 'none'} to {listed})."
            )
            update_is_enough = False
    return failures, notices, update_is_enough


# ------------------------------------------------------------------- input --


def git(root: pathlib.Path, *args: str, stdin: bytes | None = None) -> bytes:
    return subprocess.run(
        ["git", "-C", str(root), *args], input=stdin, stdout=subprocess.PIPE, check=True
    ).stdout


def wanted(path: str) -> str | None:
    if re.fullmatch(r"crates/[^/]+/src/.+\.rs", path):
        return "source"
    if re.fullmatch(r"crates/[^/]+/Cargo\.toml", path):
        return "manifest"
    return path if path in (RING_TABLE, BASELINE) else None


def build_tree(files: Iterable[tuple[str, bytes]]) -> Tree:
    parts: dict[str, dict[str, str]] = collections.defaultdict(dict)
    for path, data in files:
        text = data.decode("utf-8", "replace").replace("\r\n", "\n")
        parts[wanted(path) or ""][path] = text
    return Tree(
        parts["source"],
        parts["manifest"],
        parts[RING_TABLE].get(RING_TABLE, ""),
        parts[BASELINE].get(BASELINE),
    )


def working_tree(root: pathlib.Path) -> Tree:
    names = git(root, "ls-files", "-z", "-co", "--exclude-standard", "--", "crates", ".spec/sot", "verify")
    paths = sorted({p for p in names.decode().split("\0") if p and wanted(p)})
    return build_tree((p, (root / p).read_bytes()) for p in paths if (root / p).is_file())


def commit_tree(root: pathlib.Path, commit: str) -> Tree:
    listing = git(root, "ls-tree", "-r", "-z", commit).decode()
    blobs = []
    for entry in filter(None, listing.split("\0")):
        meta, path = entry.split("\t", 1)
        if meta.split()[1] == "blob" and wanted(path):
            blobs.append((path, meta.split()[2]))
    data = git(root, "cat-file", "--batch", stdin="".join(f"{o}\n" for _, o in blobs).encode())
    files, pos = [], 0
    for path, _ in blobs:
        end = data.index(b"\n", pos)
        size = int(data[pos:end].split()[2])
        files.append((path, data[end + 1 : end + 1 + size]))
        pos = end + 1 + size + 1
    return build_tree(files)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--base", help="commit or branch the change is made on")
    parser.add_argument("--update", action="store_true", help=f"write {BASELINE}")
    parser.add_argument(
        "--merged", action="store_true", help="the change is merged already: accept raised rows"
    )
    parser.add_argument("--root", type=pathlib.Path, default=pathlib.Path(__file__).resolve().parents[2])
    args = parser.parse_args(argv)
    root: pathlib.Path = args.root

    cache: dict[str, Scan] = {}
    tree = working_tree(root)
    head = measure(tree, cache)
    base = base_baseline = None
    if args.base:
        commit = git(root, "merge-base", "HEAD", args.base).decode().strip()
        base_tree = commit_tree(root, commit)
        base = measure(base_tree, cache)
        if base_tree.baseline is not None:
            base_baseline = parse_baseline(base_tree.baseline)

    if args.update:
        target = root / BASELINE
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(format_baseline(head.rows).encode())
        baseline = head.rows
    elif tree.baseline is None:
        print(f"{BASELINE} is missing. Create it: python3 -I {SCRIPT} --update", file=sys.stderr)
        return 1
    else:
        baseline = parse_baseline(tree.baseline)

    raised = {(m[1], m[2]) for m in RAISE_RE.finditer(os.environ.get("PR_BODY", ""))}
    failures, notices, update_is_enough = compare(
        head, baseline, base, base_baseline, None if args.merged else raised
    )
    for text in notices:
        print(f"notice: {text}")
    for text in failures:
        print(f"FAIL {text}", file=sys.stderr)
    if failures:
        command = f"python3 -I {SCRIPT} --base {args.base or '<base branch>'} --update"
        if update_is_enough:
            print(f"To record this, run and commit: {command}", file=sys.stderr)
        else:
            print(
                "Change the code first. If that is not worth it (a renamed long function, a small fix in one),\n"
                "say why in the pull request body, for the reviewer to agree, and push again:\n"
                "  Structure-Raise: <kind> <item>: <reason>\n"
                f"Then run and commit: {command}",
                file=sys.stderr,
            )
        return 1
    counts = collections.Counter(kind for kind, _ in baseline)
    print("structure check: ok, baseline " + ", ".join(f"{k} {counts[k]}" for k in KINDS))
    return 0


if __name__ == "__main__":
    sys.exit(main())
