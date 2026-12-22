#!/usr/bin/env python3
"""Symmetry of the 1.x and 2.x lines, counted by item.

Rules: `.spec/sot/structural-conventions.sot.md` sections 9 and 10. Decision:
`.spec/adr/20261222061017-symmetry-by-item.adr.md`.

An item (function, type, constant, trait, `impl`, macro) of `crates/*/src/**/*.rs`,
test code left out, climbs these steps:

  only 1.x, only 2.x   no item of that name on the other line
  elsewhere            the same name in another file of the crate
  name                 the same file and name, another signature
  signature            the same signature, another body
  equal                the same text; comments do not count

What stands between the items of a file (`use`, `mod x;`, macro calls) is one item more,
called `lines`. The list of differences is on `v2.0`, one file per crate, below
`verify/baselines/symmetry/`. It is generated; people write only the reason:

  behaviour of 1.x | public API | pending pair #<number> | connecting file | deferred

Commands:
  count <1.x ref> <2.x ref> [--crates] [--list]    numbers
  next <1.x ref> <2.x ref> <crate or path>         what can climb with the least change
  check --line v2.0 --base origin/v2.0 --other origin/v1.0
  update --other origin/v1.0 [--base origin/v2.0]  write the list (on v2.0; with --base
                                                   only the rows of changed files)
  report <1.x ref> <2.x ref> [--repo O/R] [--issue]  open pairs, stale and missing rows

`check` compares the working tree with its base, both against the head of the other line,
so a merge over there does not change the result. An item that comes closer to the other
line is not asked for a reason. A reason counts while its row names the step that the item
is on. The check reads `Symmetry-Pair: #<number>`, `Symmetry-Pair: follows` and
`Symmetry-Rename: <crate>: <old> -> <new>` from the pull request body in the environment
variable PR_BODY; the line for a renamed type covers the items in its name.

`report` never fails. With --repo it asks GitHub (`gh`) for the pull requests of the last
90 days, and it takes the line of a merged one from the history of the two branches. With
--issue it keeps its text in one issue, which it finds by a marker and its author.

Standard library only.
"""

from __future__ import annotations

import argparse
import collections
import datetime
import difflib
import importlib.util
import json
import os
import pathlib
import re
import subprocess
import sys
from typing import NamedTuple

SCRIPTS = pathlib.Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("rust_source", SCRIPTS / "rust_source.py")
assert _spec and _spec.loader
rust = importlib.util.module_from_spec(_spec)
sys.modules["rust_source"] = rust
_spec.loader.exec_module(rust)

LIST_DIR = "verify/baselines/symmetry"
SCRIPT = "verify/scripts/symmetry-check.py"
CONNECTING_FILE = "line_ext.rs"
UNCLASSIFIED = "not classified yet"
CONNECTING = "connecting file"
LASTING = ("behaviour of 1.x", "public API", CONNECTING, "deferred")
PENDING_RE = re.compile(r"pending pair #\d+")

NONE, ELSEWHERE, NAME, SIGNATURE, EQUAL = range(5)
STEPS = {ELSEWHERE: "elsewhere", NAME: "name", SIGNATURE: "signature", EQUAL: "equal"}

PAIR_RE = re.compile(r"(?mi)^\s*Symmetry-Pair:\s*(#\d+|follows)\s*$")
RENAME_RE = re.compile(r"(?mi)^\s*Symmetry-Rename:\s*([\w-]+):\s*(\S.*?) -> (\S.*?)\s*$")
TYPES = ("struct", "enum", "union", "trait", "type")

Key = tuple[str, str, str, str]  # crate, scope, kind, name


class Entry(NamedTuple):
    path: str
    item: "rust.Item"

    @property
    def crate(self) -> str:
        return self.path.split("/")[1]

    @property
    def key(self) -> Key:
        return self.crate, self.item.scope, self.item.kind, self.item.name

    @property
    def name(self) -> str:
        return "::".join(x for x in (self.item.scope, self.item.name) if x)


class Line:
    """The source files of one release line at one commit."""

    def __init__(self, files: dict[str, str]) -> None:
        self.files = files
        self.sources = {p: rust.read(t, rust.is_test_path(p)) for p, t in files.items()}
        roots = {
            f"{rust.module_directory(p)}/{name}"
            for p, s in self.sources.items()
            for name in s.test_modules
        }
        self.test_roots = roots
        for p, t in files.items():
            if not rust.is_test_path(p) and self.is_test_module(p):
                self.sources[p] = rust.read(t, True)

    def is_test_module(self, path: str) -> bool:
        """Whether a `mod` line under `cfg(test)`, or an attribute of the file, makes it test code."""
        if any(path == f"{r}.rs" or path.startswith(f"{r}/") for r in self.test_roots):
            return True
        return re.search(r"(?m)^#!\[cfg\(test\)\]", self.files[path]) is not None

    def has_module(self, directory: str, name: str) -> bool:
        return f"{directory}/{name}.rs" in self.files or f"{directory}/{name}/mod.rs" in self.files

    def entries(self, one: "Line | None" = None) -> list[Entry]:
        """The items without tests. With `one`, this is the 2.x line, and lines that name a
        module file missing on 1.x are left out (rule Y5)."""
        out = []
        for path, source in sorted(self.sources.items()):
            out += [Entry(path, item) for item in source.items if not item.test]
            rest = source.rest
            if one is not None and path in one.files:
                rest = self.without_own_modules(path, rest, one)
            text = "\n".join(line.text for line in rest)
            if text:
                out.append(Entry(path, rust.Item("lines", "", "", "", "", text, 1, 1, False)))
        return out

    def without_own_modules(self, path: str, rest: list, one: "Line") -> list:
        directory = rust.module_directory(path)
        own = {
            m[1]
            for line in rest
            if not line.scope and (m := rust.MOD_RE.fullmatch(line.text))
            if self.has_module(directory, m[1]) and not one.has_module(directory, m[1])
        }
        if not own:
            return rest
        names = "|".join(sorted(own))
        gone = re.compile(
            rf"(?:# \[ .*? \] )*(?:(?:pub (?:\( [^)]* \) )?)?mod (?:{names}) ;"
            rf"|pub (?:\( [^)]* \) )?use (?:self : : )?(?:{names}) : : .*;)",
        )
        return [line for line in rest if line.scope or not gone.fullmatch(line.text)]

    def public(self) -> dict[tuple[str, int], str]:
        by_crate: dict[str, dict] = collections.defaultdict(dict)
        for path, source in self.sources.items():
            by_crate[path.split("/")[1]][path] = source
        out: dict[tuple[str, int], str] = {}
        for crate, sources in by_crate.items():
            out.update(rust.public_items(sources, f"crates/{crate}/src/lib.rs"))
        return out

    def public_entries(self) -> dict[Entry, str]:
        return {Entry(p, self.sources[p].items[i]): name for (p, i), name in self.public().items()}


# ---------------------------------------------------------------- pairs --


def common_parts(a: str, b: str) -> int:
    return len(os.path.commonprefix([re.split(r"[/.]", a), re.split(r"[/.]", b)]))


def likeness(a: Entry, b: Entry) -> tuple[bool, bool, int]:
    """For items in different files: the same text, the same signature, the closest path."""
    return a.item.text == b.item.text, a.item.signature == b.item.signature, common_parts(a.path, b.path)


def rank(a: Entry, b: Entry) -> int:
    if a.path != b.path:
        return ELSEWHERE
    if a.item.text == b.item.text:
        return EQUAL
    return SIGNATURE if a.item.signature == b.item.signature else NAME


def pair_items(one: list[Entry], two: list[Entry]) -> list[tuple[int, int]]:
    """Index pairs of the items that belong together: same name, best in the same file."""
    left: dict[Key, list[int]] = collections.defaultdict(list)
    right: dict[Key, list[int]] = collections.defaultdict(list)
    for i, e in enumerate(one):
        left[e.key].append(i)
    for j, e in enumerate(two):
        right[e.key].append(j)
    out: list[tuple[int, int]] = []
    for key, mine in left.items():
        theirs = right.get(key, [])
        for fits in (
            lambda a, b: a.path == b.path and a.item.text == b.item.text,
            lambda a, b: a.path == b.path and a.item.cfg == b.item.cfg,
            lambda a, b: a.path == b.path,
        ):
            for i in list(mine):
                j = next((j for j in theirs if fits(one[i], two[j])), None)
                if j is not None:
                    out.append((i, j))
                    mine.remove(i)
                    theirs.remove(j)
        if key[2] == "lines":
            continue
        while mine and theirs:
            i, j = max(((i, j) for i in mine for j in theirs), key=lambda ij: likeness(one[ij[0]], two[ij[1]]))
            out.append((i, j))
            mine.remove(i)
            theirs.remove(j)
    return out


class Comparison:
    """All items of both lines with the step each has reached."""

    def __init__(self, one: Line, two: Line) -> None:
        self.one_line, self.two_line = one, two
        self.one, self.two = one.entries(), two.entries(one)
        self.of_one: dict[int, tuple[int, int]] = {}
        self.of_two: dict[int, tuple[int, int]] = {}
        for i, j in pair_items(self.one, self.two):
            step = rank(self.one[i], self.two[j])
            self.of_one[i] = (j, step)
            self.of_two[j] = (i, step)

    def step(self, side: int, index: int) -> int | None:
        """The step of an item; `None` for an item of 2.x in a path of its own."""
        found = (self.of_one if side == 1 else self.of_two).get(index)
        if found is not None:
            return found[1]
        if side == 2 and self.two[index].path not in self.one_line.files:
            return None
        return NONE

    def file_state(self, path: str) -> str:
        if self.one_line.files[path] == self.two_line.files[path]:
            return "equal"
        if path.endswith("/" + CONNECTING_FILE):
            return "connecting"
        for side, entries in ((1, self.one), (2, self.two)):
            if any(e.path == path and self.step(side, k) != EQUAL for k, e in self.by_path(side, path)):
                return "different"
        return "equal without comments and 2.x module lines"

    def by_path(self, side: int, path: str) -> list[tuple[int, Entry]]:
        if not hasattr(self, "_by_path"):
            self._by_path: dict[tuple[int, str], list[tuple[int, Entry]]] = collections.defaultdict(list)
            for s, entries in ((1, self.one), (2, self.two)):
                for k, e in enumerate(entries):
                    self._by_path[s, e.path].append((k, e))
        return self._by_path[side, path]


# ----------------------------------------------------------------- list --


class Row(NamedTuple):
    path: str  # below crates/<crate>/src/
    item: str
    step: str
    reason: str


Rows = dict[tuple[str, str], Row]  # by full path and item


def labels(entries: list[Entry]) -> list[str]:
    """Unique names within each file; variants of one name get their `cfg` or a number."""
    groups: dict[tuple[str, str], list[int]] = collections.defaultdict(list)
    for k, e in enumerate(entries):
        groups[e.path, rust.label(e.item).strip()].append(k)
    out = [""] * len(entries)
    for (_, label), members in groups.items():
        cfgs = [entries[k].item.cfg.replace(" ", "") for k in members]
        for n, k in enumerate(members, 1):
            suffix = ""
            if len(members) > 1:
                cfg = cfgs[n - 1]
                suffix = f" {cfg}" if cfg and cfgs.count(cfg) == 1 else f" #{n}"
            out[k] = label + suffix
    return out


def difference_rows(c: Comparison) -> Rows:
    """One row for each item below `equal`, without reasons."""
    rows: Rows = {}

    def add(path: str, item: str, step: str) -> None:
        reason = CONNECTING if path.endswith("/" + CONNECTING_FILE) else UNCLASSIFIED
        rows[path, item] = Row(path.split("/src/", 1)[1], item, step, reason)

    one_labels, two_labels = labels(c.one), labels(c.two)
    for i, e in enumerate(c.one):
        step = c.step(1, i)
        if step != EQUAL:
            add(e.path, one_labels[i], STEPS.get(step, "only 1.x"))
    for j, e in enumerate(c.two):
        if c.step(2, j) == NONE:
            name = two_labels[j]
            add(e.path, name if (e.path, name) not in rows else f"{name} (2.x)", "only 2.x")
    return rows


def list_path(path: str) -> bool:
    return path.startswith(LIST_DIR + "/") and path.endswith(".tsv")


CONFLICT_RE = re.compile(r"<{7} |\|{7}|={7}$|>{7} ")


def parse_list(files: dict[str, str], merging: bool = False) -> Rows:
    """The rows of the list. With `merging`, both sides of a merge conflict count, and of
    two rows for one item the one with a reason."""
    rows: Rows = {}
    for file, text in files.items():
        crate = file.rsplit("/", 1)[1][: -len(".tsv")]
        for number, line in enumerate(text.splitlines(), 1):
            if not line or line.startswith("#"):
                continue
            if CONFLICT_RE.match(line):
                if merging:
                    continue
                raise SystemExit(
                    f"{file}:{number}: a conflict. Do not edit rows: run this and commit the result:\n"
                    f"  python3 -I {SCRIPT} update --other origin/v1.0\n{rust.CATCH_UP}"
                )
            parts = line.split("\t")
            if len(parts) != 4 or not valid_reason(parts[3]):
                raise SystemExit(f"{file}:{number}: expected file, item, step and a known reason")
            key = (f"crates/{crate}/src/{parts[0]}", parts[1])
            if key not in rows or is_reason(parts[3]):
                rows[key] = Row(*parts)
    return rows


def valid_reason(reason: str) -> bool:
    return reason == UNCLASSIFIED or is_reason(reason)


def is_reason(reason: str) -> bool:
    """A reason other than "not classified yet"; the format or an explanation may follow."""
    return bool(PENDING_RE.match(reason)) or any(
        reason == r or reason.startswith(r + ": ") for r in LASTING
    )


def write_list(root: pathlib.Path, rows: Rows) -> None:
    by_crate: dict[str, list[Row]] = collections.defaultdict(list)
    for (path, _), row in sorted(rows.items()):
        by_crate[path.split("/")[1]].append(row)
    directory = root / LIST_DIR
    directory.mkdir(parents=True, exist_ok=True)
    for old in directory.glob("*.tsv"):
        if old.name[: -len(".tsv")] not in by_crate:
            old.unlink()
    for crate, members in by_crate.items():
        text = (
            f"# Differences between 1.x and 2.x in {crate}: file, item, step, reason.\n"
            f"# Generated by {SCRIPT} update; only the reason is written by hand.\n"
        ) + "".join("\t".join(row) + "\n" for row in members)
        (directory / f"{crate}.tsv").write_bytes(text.encode())


def updated_list(c: Comparison, old: Rows, touched: set[str] | None) -> Rows:
    """The generated rows with the reasons of `old`; a moved item keeps its reason."""
    by_item: dict[tuple[str, str], set[str]] = collections.defaultdict(set)
    for (path, item), row in old.items():
        by_item[path.split("/")[1], item].add(row.reason)
    fresh = difference_rows(c)
    rows: Rows = {}
    for key, row in fresh.items():
        if touched is not None and key[0] not in touched:
            continue
        reason = old[key].reason if key in old else UNCLASSIFIED
        if key not in old:
            others = by_item.get((key[0].split("/")[1], key[1]), set())
            reason = next(iter(others)) if len(others) == 1 else UNCLASSIFIED
        rows[key] = row._replace(reason=reason) if row.reason == UNCLASSIFIED else row
    if touched is not None:
        rows.update({key: row for key, row in old.items() if key[0] not in touched})
    return rows


# ---------------------------------------------------------------- check --


class Body(NamedTuple):
    pair: str | None
    renames: dict[tuple[str, str], str]  # crate and old name: new name


def read_body(text: str) -> Body:
    text = rust.body_lines(text)
    pair = PAIR_RE.search(text)
    renames = {(m[1], m[2]): m[3] for m in RENAME_RE.finditer(text)}
    return Body(pair[1] if pair else None, renames)


def renamed_text(entry: Entry, renames: dict[tuple[str, str], str]) -> tuple[str, str, str]:
    """The text of an item with the stated renames of its crate applied."""
    texts = entry.item.text
    for (crate, old), new in renames.items():
        if crate == entry.crate:
            word, other = old.rsplit("::", 1)[-1], new.rsplit("::", 1)[-1]
            inside = re.compile(rf"(?<!\w){re.escape(word)}(?!\w)")
            texts = tuple(inside.sub(lambda _: other, text) for text in texts)
    return texts


def match_changes(
    before: list[Entry], after: list[Entry], renames: dict[tuple[str, str], str]
) -> tuple[list[tuple[int, int]], list[int], list[int], list[str]]:
    """Pairs of an item before and after the change, new and removed ones, unused renames."""
    pairs = pair_items(before, after)
    old_left = set(range(len(before))) - {i for i, _ in pairs}
    new_left = set(range(len(after))) - {j for _, j in pairs}
    unused = []
    names = {(e.crate, e.name): e.item.kind for e in before}
    # Lines for one item first, then lines for a type, which take the rest along.
    ordered = sorted(renames.items(), key=lambda r: names.get(r[0]) in TYPES)
    for (crate, old), new in ordered:
        hits = 0
        is_type = any(
            (before[i].crate, before[i].name) == (crate, old) and before[i].item.kind in TYPES
            for i in old_left
        )
        inside = re.compile(rf"(?<!\w){re.escape(old)}(?!\w)")
        for i in sorted(old_left):
            name = before[i].name
            if before[i].crate != crate or not (name == old or (is_type and inside.search(name))):
                continue
            wanted = new if name == old else inside.sub(lambda _: new, name)
            j = next(
                (
                    j
                    for j in sorted(new_left)
                    if (after[j].crate, after[j].name) == (crate, wanted)
                    and after[j].item.kind == before[i].item.kind
                ),
                None,
            )
            if j is not None:
                pairs.append((i, j))
                old_left.discard(i)
                new_left.discard(j)
                hits += 1
        if not hits:
            unused.append(f"{crate}: {old} -> {new}")
    return pairs, sorted(new_left), sorted(old_left), unused


def check(line: str, before: Line, after: Line, other: Line, rows: Rows, body: Body) -> tuple[list[str], list[str]]:
    """Failures and notices of a change on `line` (`v1.0` or `v2.0`)."""
    side = 1 if line == "v1.0" else 2
    old = Comparison(before, other) if side == 1 else Comparison(other, before)
    new = Comparison(after, other) if side == 1 else Comparison(other, after)
    old_own, new_own = (old.one, new.one) if side == 1 else (old.two, new.two)
    new_other = new.two if side == 1 else new.one
    new_labels, old_labels = labels(new_own), labels(old_own)
    one_labels = labels(new.one)
    failures: list[str] = []
    notices: list[str] = []

    old_public = before.public_entries()
    new_public = set(after.public_entries().values())
    either_public = set(after.public_entries()) | set(other.public_entries())

    def covered(where: str) -> bool:
        """Whether the pair line lets it pass; what it lets pass is always shown."""
        if body.pair:
            notices.append(f"{where}: passes with Symmetry-Pair: {body.pair}.")
        return bool(body.pair)

    def differs_by(entry: Entry, index: int) -> int | None:
        """Words by which `entry` differs from the partner of the item `index`."""
        mate = counterpart(index)
        if mate is None:
            return None
        return changed_words(" ".join(entry.item.text), " ".join(new_other[mate].item.text))

    def counterpart(index: int) -> int | None:
        found = (new.of_one if side == 1 else new.of_two).get(index)
        return found[0] if found else None

    def reason_of(index: int) -> str:
        entry = new_own[index]
        keys = [(entry.path, new_labels[index]), (entry.path, f"{new_labels[index]} (2.x)")]
        mate = counterpart(index)
        if side == 2 and mate is not None:
            keys.insert(0, (new.one[mate].path, one_labels[mate]))
        step = STEPS.get(new.step(side, index), f"only {side}.x")
        for key in keys:
            if key in rows and is_reason(rows[key].reason):
                if rows[key].step == step:
                    return rows[key].reason
                notices.append(f"{key[0]}: {key[1]}: the reason is stale, its row says {rows[key].step}, not {step}.")
        return CONNECTING if entry.path.endswith("/" + CONNECTING_FILE) else ""

    def explained(index: int, where: str) -> bool:
        reason = reason_of(index)
        if reason.startswith("public API"):
            mate = counterpart(index)
            names = {new_own[index]} | ({new_other[mate]} if mate is not None else set())
            if not names & either_public:
                failures.append(f"{where}: the reason is public API, but the item is not reachable from outside of its crate.")
                return True
        return bool(reason)

    pairs, added, removed, unused = match_changes(old_own, new_own, body.renames)
    for text in unused:
        failures.append(f"Symmetry-Rename names no such change: {text}")

    for i, j in pairs:
        a, b = old_own[i], new_own[j]
        if a.path == b.path and a.name == b.name:
            if a.item.text == b.item.text or renamed_text(a, body.renames) == b.item.text:
                continue
        where = f"{b.path}: {new_labels[j]}"
        if a in old_public and (old_public[a] not in new_public or a.item.signature != b.item.signature):
            notices.append(f"{where}: a public item changed its path, name or signature (rule Y4).")
        was, now = old.step(side, i), new.step(side, j)
        if now is None or now == EQUAL:
            continue
        sizes = (differs_by(a, j), differs_by(b, j))
        further = None not in sizes and sizes[1] > sizes[0]
        if was is not None and now > was and further:
            notices.append(f"{where}: climbs to {STEPS[now]}, but differs in {sizes[1]} words, before {sizes[0]}.")
        if b.item.kind == "lines" and now == was and further:
            notices.append(f"{where}: differed before and differs more now.")
        if was is None:  # from a path of 2.x into a shared file
            added.append(j)
        elif now < was:
            if not (explained(j, where) or covered(where)):
                failures.append(f"{where}: was {STEPS[was]}, is now {STEPS.get(now, 'on this line only')}.")
        elif now == was and b.item.kind != "lines" and a.item.text != b.item.text:
            if None not in sizes and sizes[1] < sizes[0]:
                continue  # closer to the other line
            if not (explained(j, where) or covered(where)):
                failures.append(f"{where}: changed, differs from the other line ({STEPS.get(now, 'not there')}), and has no reason.")

    for j in added:
        now = new.step(side, j)
        entry = new_own[j]
        where = f"{entry.path}: {new_labels[j]}"
        if now is None or now == EQUAL or entry.path.endswith("/" + CONNECTING_FILE):
            continue
        if entry.item.kind == "lines" or covered(where):
            continue
        if side == 2 and now == NONE:
            failures.append(f"{where}: new in a file that 1.x has too. Move it to the module of its feature, or name the pair.")
        elif not explained(j, where):
            failures.append(f"{where}: new, and differs from the other line ({STEPS.get(now, 'not there')}).")

    gone_files: collections.Counter = collections.Counter()
    for i in removed:
        a = old_own[i]
        where = f"{a.path}: {old_labels[i]}"
        if a in old_public and old_public[a] not in new_public:
            notices.append(f"{where}: a public item was removed (rule Y4).")
        found = (old.of_one if side == 1 else old.of_two).get(i)
        if found is None:
            continue
        mate = found[0]
        left = (new.of_two if side == 1 else new.of_one).get(mate)
        relevant = side == 2 or new_other[mate].path in before.files
        if left is None and relevant and a.item.kind != "lines":
            key = (new_other[mate].path, (labels(new.two) if side == 1 else one_labels)[mate])
            named = key in rows and is_reason(rows[key].reason) and rows[key].step == f"only {3 - side}.x"
            if named or covered(where):
                continue
            if a.path in after.files:
                failures.append(f"{where}: removed here, still on the other line.")
            else:
                gone_files[a.path] += 1
    for path, number in gone_files.items():
        failures.append(f"{path}: removed here, {number} of its items are still on the other line.")

    for path in sorted(after.files.keys() - before.files.keys()):
        if rust.is_test_path(path) and not after.is_test_module(path):
            notices.append(f"{path}: named like a test file, but nothing puts it under cfg(test).")
    return sorted(set(failures)), sorted(set(notices))


# --------------------------------------------------------------- output --


def percent(part: int, whole: int) -> str:
    return f"{100 * part / whole:.1f}%" if whole else "-"


def count_table(c: Comparison, by_crate: bool) -> str:
    groups = ["all"]
    if by_crate:
        groups += sorted({p.split("/")[1] for p in c.one_line.files})
    header = [
        "", "1.x items", "equal", "share", "signature", "name", "elsewhere", "only 1.x", "only 2.x",
        "| files equal", "differ", "only 1.x", "connecting",
    ]  # fmt: skip
    lines = [header]
    for group in groups:
        steps: collections.Counter = collections.Counter()
        for side, entries in ((1, c.one), (2, c.two)):
            for k, e in enumerate(entries):
                if e.item.kind == "lines" or group not in ("all", e.crate):
                    continue
                step = c.step(side, k)
                if side == 1:
                    steps[step] += 1
                elif step == NONE:
                    steps["only 2.x"] += 1
        mine = [p for p in c.one_line.files if group in ("all", p.split("/")[1])]
        states = collections.Counter(c.file_state(p) if p in c.two_line.files else "only" for p in mine)
        total = sum(steps[s] for s in range(5))
        equal_files = states["equal"] + states["equal without comments and 2.x module lines"]
        lines.append(
            [
                group, total, steps[EQUAL], percent(steps[EQUAL], total), steps[SIGNATURE], steps[NAME],
                steps[ELSEWHERE], steps[NONE], steps["only 2.x"],
                f"| {equal_files}", states["different"], states["only"], states["connecting"],
            ]  # fmt: skip
        )
        if group == "all":
            extra = states["equal without comments and 2.x module lines"]
    widths = [max(len(str(row[k])) for row in lines) for k in range(len(header))]
    text = "\n".join("  ".join(str(v).rjust(w) if k else str(v).ljust(w) for k, (v, w) in enumerate(zip(row, widths))) for row in lines)
    return f"{text}\nOf the equal files, {extra} differ only in comments or in lines for modules that 1.x does not have."


def changed_words(a: str, b: str) -> int:
    x, y = a.split(), b.split()
    if len(x) * len(y) > 4_000_000:
        return abs(len(x) - len(y)) + sum(((collections.Counter(x) - collections.Counter(y)) + (collections.Counter(y) - collections.Counter(x))).values())
    blocks = difflib.SequenceMatcher(None, x, y, autojunk=False).get_matching_blocks()
    same = sum(block.size for block in blocks)
    return len(x) + len(y) - 2 * same


def next_items(c: Comparison, place: str) -> list[str]:
    """What can climb in a crate or below a path, by step and size of the change."""

    def inside(e: Entry) -> bool:
        return e.crate == place or e.path == place or e.path.startswith(place.rstrip("/") + "/")

    names = labels(c.one)
    out: list[tuple[int, int, str]] = []
    free = [e for j, e in enumerate(c.two) if j not in c.of_two and e.item.kind != "lines"]
    for i, e in enumerate(c.one):
        step = c.step(1, i)
        if not inside(e) or step == EQUAL:
            continue
        text = " ".join(e.item.text)
        where = f"{e.path}: {names[i]}"
        if step == NONE:
            best: tuple[float, Entry | None] = (0.7, None)
            for f in free:
                if (f.crate, f.item.kind) != (e.crate, e.item.kind):
                    continue
                match = difflib.SequenceMatcher(None, text.split(), " ".join(f.item.text).split(), autojunk=False)
                if match.real_quick_ratio() > best[0] and match.quick_ratio() > best[0]:
                    best = max(best, (match.ratio(), f), key=lambda x: x[0])
            if best[1] is None:
                out.append((4, 0, f"only 1.x   {where}"))
            else:
                f = best[1]
                out.append((1, round(100 * (1 - best[0])), f"rename?    {where}  is like  {f.path}: {f.name} ({best[0]:.0%})"))
            continue
        other = c.two[c.of_one[i][0]]
        words = changed_words(text, " ".join(other.item.text))
        if step == ELSEWHERE:
            out.append((0, words, f"place      {where}  is in  {other.path} ({words} words)"))
        elif step == NAME:
            out.append((2, words, f"signature  {where} ({words} words)"))
        else:
            out.append((3, words, f"body       {where} ({words} words)"))
    lines = [text for _, _, text in sorted(out)]
    own = [e for j, e in enumerate(c.two) if inside(e) and c.step(2, j) == NONE and e.item.kind != "lines"]
    return lines + [f"only 2.x   {e.path}: {rust.label(e.item)}" for e in own]


# -------------------------------------------------------------- report --


REPORT_MARKER = "<!-- arks:symmetry-report -->"
REPORT_TITLE = "Symmetry of 1.x and 2.x: open pairs and stale rows"
REPORT_DAYS = 90
REPORT_ROWS = 30


class Pull(NamedTuple):
    number: int
    state: str  # open, merged or closed
    body: str
    line: str = ""  # v1.0 or v2.0, for a merged one


def open_pairs(pulls: list[Pull], rows: Rows) -> list[str]:
    """Merged first halves whose second half is not merged on the other line."""
    by_number = {p.number: p for p in pulls}
    named = collections.defaultdict(list)  # number: the pull requests that name it as their pair
    for p in pulls:
        for m in PAIR_RE.finditer(rust.body_lines(p.body)):
            if m[1] != "follows":
                named[int(m[1][1:])].append(p)
    out = []
    for p in sorted(pulls):
        pair = read_body(p.body).pair
        if p.state != "merged" or not p.line or pair is None:
            continue
        others = list(named[p.number])
        if pair != "follows" and int(pair[1:]) in by_number:
            others.append(by_number[int(pair[1:])])
        if not any(o.state == "merged" and o.line not in ("", p.line) for o in others):
            waiting = ", ".join(f"#{o.number} ({o.state}{' on ' + o.line if o.line else ''})" for o in others)
            out.append(f"#{p.number} on {p.line}: {waiting or 'no other half yet'}")
    for (path, item), row in sorted(rows.items()):
        if m := re.match(r"pending pair #(\d+)", row.reason):
            state = by_number[int(m[1])].state if int(m[1]) in by_number else "not seen"
            if state in ("merged", "closed"):
                out.append(f"`{path}`: {item}: pending pair #{m[1]} is {state}")
    return out


def unplaced(pulls: list[Pull]) -> list[str]:
    """Merged pull requests with a pair line that are not in the history of the two branches."""
    return [f"#{p.number}" for p in sorted(pulls) if p.state == "merged" and not p.line and read_body(p.body).pair]


def report_text(c: Comparison, rows: Rows, pulls: list[Pull] | None) -> str:
    fresh = difference_rows(c)
    stale = sorted(k for k in rows if k not in fresh)
    missing = sorted(k for k in fresh if k not in rows)
    moved = sorted(k for k in rows if k in fresh and rows[k].step != fresh[k].step)

    def section(title: str, lines: list[str]) -> list[str]:
        shown = [f"- {line}" for line in lines[:REPORT_ROWS]]
        if len(lines) > REPORT_ROWS:
            shown.append(f"- and {len(lines) - REPORT_ROWS} more")
        return [f"### {title}: {len(lines)}", "", *shown, *([""] if shown else [])]

    parts = [REPORT_MARKER, "", "```text", count_table(c, True), "```", ""]
    if pulls is not None:
        parts += section("Open pairs", open_pairs(pulls, rows))
        parts += section("Merged pull requests with a pair line that are on neither branch", unplaced(pulls))
    parts += section("Rows for items that are equal or gone", [f"`{p}`: {i}" for p, i in stale])
    parts += section("Differences without a row", [f"`{p}`: {i}" for p, i in missing])
    parts += section(
        "Rows with another step", [f"`{p}`: {i}: {rows[p, i].step}, now {fresh[p, i].step}" for p, i in moved]
    )
    parts.append(f"`python3 -I {SCRIPT} update --other origin/v1.0` on `v2.0` writes the list anew.")
    return "\n".join(parts) + "\n"


def gh(*args: str, stdin: str | None = None) -> str:
    return subprocess.run(["gh", *args], input=stdin, stdout=subprocess.PIPE, text=True, check=True).stdout


def merged_on(root: pathlib.Path, commit: str) -> set[int]:
    """Numbers of the pull requests merged into a branch, from its merge commits."""
    log = rust.git(root, "log", "--first-parent", "--format=%s", commit).decode()
    return {int(n) for n in re.findall(r"(?m)^Merge pull request #(\d+) ", log)}


def recent_pulls(root: pathlib.Path, repo: str, one: str, two: str) -> list[Pull]:
    """From the list of issues, which holds pull requests as well."""
    since = (datetime.date.today() - datetime.timedelta(days=REPORT_DAYS)).isoformat()
    lines = {n: "v1.0" for n in merged_on(root, one)} | {n: "v2.0" for n in merged_on(root, two)}
    path = f"repos/{repo}/issues?state=all&per_page=100&since={since}T00:00:00Z"
    fields = "{number, state, body, pull: (.pull_request != null), merged: (.pull_request.merged_at != null)}"
    out = gh("api", "--paginate", path, "--jq", f".[] | {fields} | tojson")
    found = [json.loads(line) for line in out.splitlines() if line]
    return [
        Pull(f["number"], "merged" if f["merged"] else f["state"], f["body"] or "", lines.get(f["number"], ""))
        for f in found
        if f["pull"]
    ]


def keep_issue(repo: str, text: str, author: str) -> None:
    """Edit the open issue with the marker that `author` has written, or create one."""
    query = (
        f'.[] | select(.user.login == "{author}" and .pull_request == null) '
        f'| select((.body // "") | startswith("{REPORT_MARKER}")) | .number'
    )
    numbers = gh("api", "--paginate", f"repos/{repo}/issues?state=open&per_page=100", "--jq", query).split()
    if numbers:
        gh("issue", "edit", numbers[0], "-R", repo, "--body-file", "-", stdin=text)
    else:
        gh("issue", "create", "-R", repo, "--title", REPORT_TITLE, "--body-file", "-", stdin=text)


def run_report(args: argparse.Namespace) -> int:
    comparison = Comparison(line_at(args.root, args.one), line_at(args.root, args.two))
    rows = parse_list(rust.commit_files(args.root, args.two, list_path))
    pulls = recent_pulls(args.root, args.repo, args.one, args.two) if args.repo else None
    text = report_text(comparison, rows, pulls)
    print(text)
    if args.repo and args.issue:
        keep_issue(args.repo, text, args.author)
    return 0


# ------------------------------------------------------------- commands --


def line_at(root: pathlib.Path, commit: str) -> Line:
    return Line(rust.commit_files(root, commit, rust.SOURCE_PATH_RE.fullmatch))


def working_line(root: pathlib.Path) -> Line:
    return Line(rust.working_files(root, rust.SOURCE_PATH_RE.fullmatch, ["crates"]))


def run_check(args: argparse.Namespace) -> int:
    root: pathlib.Path = args.root
    if args.line not in ("v1.0", "v2.0"):
        print(f"symmetry check: nothing to compare on {args.line}")
        return 0
    base = rust.git(root, "merge-base", "HEAD", args.base).decode().strip()
    if args.line == "v2.0":
        files = rust.working_files(root, list_path, [LIST_DIR])
    else:
        files = rust.commit_files(root, args.other, list_path)
    if not files:
        print(f"symmetry check: there is no list in {LIST_DIR} on v2.0 yet")
    body = read_body(os.environ.get("PR_BODY", ""))
    failures, notices = check(
        args.line, line_at(root, base), working_line(root), line_at(root, args.other), parse_list(files), body
    )
    for text in notices:
        print(f"notice: {text}")
    for text in failures:
        print(f"FAIL {text}", file=sys.stderr)
    if failures:
        print(
            "Make the item equal to the other line. If its other half is another pull request, put the line\n"
            "`Symmetry-Pair: #<number>` (or `follows`) into the pull request body and push again. If the difference\n"
            f"lasts, write its reason into {LIST_DIR}/<crate>.tsv on v2.0; `python3 -I {SCRIPT} update\n"
            "--base origin/v2.0 --other origin/v1.0` writes the row. For a change that only v1.0 needs: the pair line\n"
            "with `follows` now, and the row with its reason in the next pull request on v2.0.",
            file=sys.stderr,
        )
        return 1
    print("symmetry check: ok" + (f", pair {body.pair}" if body.pair else ""))
    return 0


def run_update(args: argparse.Namespace) -> int:
    root: pathlib.Path = args.root
    two = working_line(root)
    comparison = Comparison(line_at(root, args.other), two)
    old = parse_list(rust.working_files(root, list_path, [LIST_DIR]), merging=True)
    touched = None
    if args.base and old:
        base = rust.git(root, "merge-base", "HEAD", args.base).decode().strip()
        before = rust.commit_files(root, base, rust.SOURCE_PATH_RE.fullmatch)
        touched = {p for p in before.keys() | two.files.keys() if before.get(p) != two.files.get(p)}
    rows = updated_list(comparison, old, touched)
    write_list(root, rows)
    reasons = collections.Counter(re.split(r"[:#]", r.reason)[0].strip() for r in rows.values())
    print(f"{len(rows)} rows: " + ", ".join(f"{k} {n}" for k, n in reasons.most_common()))
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--root", type=pathlib.Path, default=SCRIPTS.parents[1])
    commands = parser.add_subparsers(dest="command", required=True)
    count = commands.add_parser("count", help="numbers of two refs")
    following = commands.add_parser("next", help="what can climb with the least change")
    reporting = commands.add_parser("report", help="open pairs, stale and missing rows")
    reporting.add_argument("--repo", help="owner/name on GitHub")
    reporting.add_argument("--issue", action="store_true", help="keep the report in one issue")
    reporting.add_argument("--author", default="github-actions[bot]", help="who writes that issue")
    for command in (count, following, reporting):
        command.add_argument("one", help="1.x ref")
        command.add_argument("two", help="2.x ref")
    count.add_argument("--crates", action="store_true", help="one line per crate as well")
    count.add_argument("--list", action="store_true", help="files by state")
    following.add_argument("place", help="crate name, directory or file")
    checking = commands.add_parser("check", help="judge the change of the working tree")
    checking.add_argument("--line", required=True, help="base branch: v1.0 or v2.0")
    checking.add_argument("--base", required=True)
    checking.add_argument("--other", required=True)
    updating = commands.add_parser("update", help="write the list, on v2.0")
    updating.add_argument("--base")
    updating.add_argument("--other", required=True)
    args = parser.parse_args(argv)

    if args.command == "check":
        return run_check(args)
    if args.command == "update":
        return run_update(args)
    if args.command == "report":
        return run_report(args)
    comparison = Comparison(line_at(args.root, args.one), line_at(args.root, args.two))
    if args.command == "next":
        print("\n".join(next_items(comparison, args.place)))
        return 0
    print(count_table(comparison, args.crates))
    if args.list:
        for path in sorted(comparison.one_line.files):
            state = comparison.file_state(path) if path in comparison.two_line.files else "only 1.x"
            if state != "equal":
                print(f"{state}\t{path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
