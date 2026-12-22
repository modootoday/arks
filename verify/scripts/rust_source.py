"""Read Rust source from Git, as tokens and as items, for the checks in this directory.

Not a compiler front end: it knows comments, literals, brackets and the shape of
items, which is enough to compare two texts of formatted code. Standard library only.
Its callers load it with `importlib`, since `python3 -I` leaves the directory of the
script out of the module path.
"""

from __future__ import annotations

import pathlib
import re
import subprocess
import sys
from typing import Callable, Iterable, NamedTuple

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
SOURCE_PATH_RE = re.compile(r"crates/[^/]+/src/.+\.rs")
BLOCK_COMMENT_RE = re.compile(r"/\*|\*/")
TEST_PATH_RE = re.compile(r"/tests/|/tests?\.rs$|_tests?\.rs$")

# The required `History` check refuses merge commits in a pull request.
CATCH_UP = (
    "To catch up with the base, replay your commits on it instead of merging it: the History check\n"
    "refuses merge commits. If the branch is pushed already, use a new branch and a pull request\n"
    "that replaces the old one."
)

OPEN = {"(": ")", "[": "]", "{": "}"}
CLOSE = frozenset(OPEN.values())
QUALIFIERS = frozenset(("default", "const", "async", "unsafe", "safe", "extern"))
CONTAINERS = frozenset(("impl", "trait", "mod"))
LEAVES = frozenset(("fn", "struct", "enum", "union", "type", "const", "static"))


class Token(NamedTuple):
    text: str
    line: int
    is_word: bool


class Comment(NamedTuple):
    text: str
    line: int


class Item(NamedTuple):
    """One item. `attributes`, `signature` and `body` are texts of tokens."""

    kind: str  # fn, struct, enum, union, type, const, static, macro, trait, impl, mod
    scope: str  # enclosing modules, impl or trait, joined with `::`
    name: str
    attributes: str
    signature: str
    body: str
    start: int
    end: int
    test: bool

    @property
    def cfg(self) -> str:
        return " ".join(re.findall(r"# \[ cfg \( .*? \) \]", self.attributes))

    @property
    def text(self) -> tuple[str, str, str]:
        return self.attributes, self.signature, self.body


class Line(NamedTuple):
    """What stands outside of items: a `use`, a `mod x;`, a macro call, an inner attribute."""

    scope: str
    text: str


# ---------------------------------------------------------------- input --


def git(root: pathlib.Path, *args: str, stdin: bytes | None = None) -> bytes:
    return subprocess.run(
        ["git", "-C", str(root), *args], input=stdin, stdout=subprocess.PIPE, check=True
    ).stdout


def decode(data: bytes) -> str:
    return data.decode("utf-8", "replace").replace("\r\n", "\n")


def commit_files(root: pathlib.Path, commit: str, wanted: Callable[[str], object]) -> dict[str, str]:
    """Texts of the wanted files of a commit, by path."""
    blobs = []
    for entry in filter(None, git(root, "ls-tree", "-r", "-z", commit).decode().split("\0")):
        meta, path = entry.split("\t", 1)
        if meta.split()[1] == "blob" and wanted(path):
            blobs.append((path, meta.split()[2]))
    data = git(root, "cat-file", "--batch", stdin="".join(f"{o}\n" for _, o in blobs).encode())
    files, pos = {}, 0
    for path, _ in blobs:
        end = data.index(b"\n", pos)
        size = int(data[pos:end].split()[2])
        files[path] = decode(data[end + 1 : end + 1 + size])
        pos = end + 1 + size + 1
    return files


def working_files(
    root: pathlib.Path, wanted: Callable[[str], object], places: Iterable[str]
) -> dict[str, str]:
    """Texts of the wanted files of the working tree below `places`, new ones included."""
    names = git(root, "ls-files", "-z", "-co", "--exclude-standard", "--", *places)
    paths = sorted({p for p in names.decode().split("\0") if p and wanted(p)})
    return {p: decode((root / p).read_bytes()) for p in paths if (root / p).is_file()}


def body_lines(body: str) -> str:
    """A pull request body without HTML comments and code blocks.

    A line that a check acts on has to be one that the reviewer sees as such.
    """
    out: list[str] = []
    fence = ""
    comment = False
    for line in body.replace("\r\n", "\n").split("\n"):
        if not comment:
            mark = re.match(r" {0,3}(`{3,}|~{3,})(.*)", line)
            if fence:
                if mark and mark[1].startswith(fence) and not mark[2].strip():
                    fence = ""
                continue
            if mark and not (mark[1][0] == "`" and "`" in mark[2]):
                fence = mark[1]
                continue
        kept = ""
        while line:
            if comment:
                _, end, line = line.partition("-->")
                comment = not end
            else:
                text, start, line = line.partition("<!--")
                kept += text
                comment = bool(start)
        if not re.match(r" {4}|\t", kept):
            out.append(kept)
    return "\n".join(out)


# --------------------------------------------------------------- tokens --


def scan_tokens(text: str) -> tuple[list[Token], list[Comment]]:
    tokens: list[Token] = []
    comments: list[Comment] = []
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
        if m.group("comment") is None:
            tokens.append(Token(sys.intern(m.group()), line, m.group("word") is not None))
        else:
            comments.append(Comment(text[m.start() : end], line))
        line += text.count("\n", m.start(), end)
        pos = end
    return tokens, comments


def tokenize(text: str) -> list[Token]:
    return scan_tokens(text)[0]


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


# ---------------------------------------------------------------- files --


def module_directory(path: str) -> str:
    """Directory of the module files that `path` declares."""
    parent, name = path.rsplit("/", 1)
    return parent if name in ("lib.rs", "main.rs", "mod.rs") else f"{parent}/{name[:-3]}"


def is_test_path(path: str) -> bool:
    return TEST_PATH_RE.search(path) is not None


# ---------------------------------------------------------------- items --


def impl_name(header: list[str]) -> str:
    """`Trait for Type` of an `impl` header, however generics, lifetimes and paths are written."""
    words = header[1:]
    if words[:1] == ["<"]:
        depth = 0
        for k, word in enumerate(words):
            depth += (word == "<") - (word == ">" and words[k - 1] != "-")
            if depth == 0:
                words = words[k + 1 :]
                break
    if "where" in words:
        words = words[: words.index("where")]
    text = " ".join(w for w in words if not (w.startswith("'") and not w.endswith("'")))
    text = re.sub(r"(?:(?:r#)?\w+ : : )+(?=\w)", "", text)  # `std::fmt::Display` is `Display`
    text = re.sub(r"^: : ", "", text)
    previous = None
    while previous != text:  # what the lifetimes leave behind
        previous = text
        text = re.sub(r"< , ", "< ", text)
        text = re.sub(r" ,(?= [>,])", "", text)
        text = re.sub(r" < >", "", text)
    text = re.sub(r" ?([<>,&()\[\]!;+:=]) ?", r"\1", text)
    text = re.sub(r"\s*\bfor\b\s*", " for ", text)
    return text.replace(",", ", ").strip()


class Parser:
    def __init__(self, tokens: list[Token], test: bool) -> None:
        self.t = tokens
        self.items: list[Item] = []
        self.rest: list[Line] = []
        self.test_modules: list[str] = []
        self.container(0, len(tokens), (), test)

    def words(self, i: int, j: int) -> list[str]:
        """The tokens without a comma before a closing bracket, which rustfmt adds when it
        wraps a list. So `(a,)` and `(a)` read the same."""
        t = self.t
        return [
            t[k].text
            for k in range(i, j)
            if not (t[k].text == "," and k + 1 < len(t) and t[k + 1].text in CLOSE)
        ]

    def group_end(self, i: int, end: int) -> int:
        """Index after the bracket group that opens at `i`."""
        depth = 0
        while i < end:
            if self.t[i].text in OPEN:
                depth += 1
            elif self.t[i].text in CLOSE:
                depth -= 1
                if depth == 0:
                    return i + 1
            i += 1
        return end

    def find(self, i: int, end: int, stops: tuple[str, ...], braces: bool = False) -> int:
        """First index of one of `stops` outside of brackets; `braces` steps over `{}` as well."""
        groups = ("(", "[", "{") if braces else ("(", "[")
        while i < end:
            if self.t[i].text in stops:
                return i
            i = self.group_end(i, end) if self.t[i].text in groups else i + 1
        return end

    def leftover(self, i: int, j: int, scope: tuple[str, ...], test: bool) -> None:
        if not test and i < j:
            self.rest.append(Line("::".join(scope), " ".join(self.words(i, j))))

    def add(
        self, kind: str, scope: tuple[str, ...], name: str, parts: tuple[int, int, int, int], test: bool
    ) -> None:
        """`parts`: where the attributes, the signature and the body start, and the end."""
        start, signature, body, end = parts
        self.items.append(
            Item(
                kind,
                "::".join(scope),
                name,
                " ".join(self.words(start, signature)),
                " ".join(self.words(signature, body)),
                " ".join(self.words(body, end)),
                self.t[start].line,
                self.t[max(start, end - 1)].line,
                test,
            )
        )

    def container(self, i: int, end: int, scope: tuple[str, ...], test: bool) -> None:
        while i < end:
            i = self.item(i, end, scope, test)

    def item(self, i: int, end: int, scope: tuple[str, ...], test: bool) -> int:
        """Read what starts at `i`; return the index after it."""
        t, start = self.t, i
        while i < end and t[i].text == "#":
            stop = attribute_end(t, i)
            texts = self.words(i, stop)
            if texts[1:2] == ["!"]:  # an inner attribute is a line of the file
                self.leftover(start, stop, scope, test)
                return stop
            test = test or is_test_attribute(texts)
            i = stop
        signature = i
        if i < end and t[i].text == "pub":
            i += 1
            if i < end and t[i].text == "(":
                i = self.group_end(i, end)
        while i < end and t[i].text in QUALIFIERS:
            after = t[i + 1].text if i + 1 < end else ""
            if t[i].text == "const" and after != "fn" and after not in QUALIFIERS:
                break
            i += 1
            if t[i - 1].text == "extern" and after.endswith('"'):
                i += 1
        word = t[i].text if i < end else ""
        name = t[i + 1].text if i + 1 < end else ""
        named = i + 1 < end and t[i + 1].is_word

        if word == "{" and "extern" in self.words(signature, i):
            stop = self.group_end(i, end)
            self.leftover(start, i, scope, test)
            self.container(i + 1, stop - 1, (*scope, "extern"), test)
            return stop
        if word == "macro_rules" and name == "!":
            stop = self.group_end(i + 3, end)
            stop += stop < end and t[stop].text == ";"
            self.add("macro", scope, t[i + 2].text, (start, signature, i + 3, stop), test)
            return stop
        if word in CONTAINERS and (named or word == "impl"):
            opening = self.find(i, end, ("{", ";"))
            if opening >= end or t[opening].text == ";":
                stop = min(opening + 1, end)
                if word == "mod" and test:
                    self.test_modules.append(name)
                self.leftover(start, stop, scope, test)
                return stop
            stop = self.group_end(opening, end)
            if word == "impl":
                name = impl_name(self.words(i, opening))
            test = test or (word, name) == ("mod", "tests")
            self.add(word, scope, name, (start, signature, opening, opening), test)
            self.container(opening + 1, stop - 1, (*scope, name), test)
            return stop
        if word in LEAVES and named:
            if word in ("type", "const", "static"):
                stop = min(self.find(i, end, (";",), braces=True) + 1, end)
                body = min(self.find(i, stop, ("=",), braces=True), stop - 1)
                if name == "mut":
                    name = t[i + 2].text
            else:
                body = self.find(i, end, ("{", ";"))
                is_block = body < end and t[body].text == "{"
                stop = self.group_end(body, end) if is_block else min(body + 1, end)
            self.add(word, scope, name, (start, signature, body, stop), test)
            return stop
        # `use`, `extern crate` or a macro call, up to its semicolon or closing brace.
        stop = self.find(i, end, (";", "{"))
        if stop < end and t[stop].text == "{":
            stop = self.group_end(stop, end)
            if word == "use" or (stop < end and t[stop].text == ";"):
                stop = self.find(stop, end, (";",)) + 1
        else:
            stop += 1
        stop = max(min(stop, end), start + 1)
        self.leftover(start, stop, scope, test)
        return stop


class Source(NamedTuple):
    """One file: its items, the tokens outside of items, its comments and test modules."""

    items: list[Item]
    rest: list[Line]
    comments: list[Comment]
    test_modules: list[str]


def read(text: str, test: bool = False) -> Source:
    tokens, comments = scan_tokens(text)
    parser = Parser(tokens, test)
    return Source(parser.items, parser.rest, comments, parser.test_modules)


def label(item: Item) -> str:
    """The item as people write it: `fn Type::name`."""
    return f"{item.kind} " + "::".join(x for x in (item.scope, item.name) if x)


# --------------------------------------------------------------- public --


VISIBLE_RE = re.compile(r"(?:# \[ .*? \] )*pub (?!\()")
USE_RE = re.compile(r"(?:# \[ .*? \] )*pub use (?:: : )?(.*) ;")
MOD_RE = re.compile(r"(?:# \[ .*? \] )*(?:pub (?:\( [^)]* \) )?)?mod (\w+) ;")


def use_paths(tree: str) -> list[tuple[list[str], str]]:
    """`a :: { b , c as d , e :: * }` as pairs of a path and the name it gets."""
    out: list[tuple[list[str], str]] = []

    def walk(words: list[str], prefix: list[str]) -> None:
        path, i = list(prefix), 0
        while i < len(words):
            if words[i] == "{":
                depth, part = 0, []
                for w in words[i:]:
                    if w == "{":
                        depth += 1
                        if depth == 1:
                            continue
                    if w == "}":
                        depth -= 1
                    if depth == 0 or (depth == 1 and w == ","):
                        if part:
                            walk(part, path)
                        part = []
                        if depth == 0:
                            break
                    else:
                        part.append(w)
                return
            if words[i] == "as":
                out.append((path, words[i + 1]))
                return
            if words[i] != ":":
                path.append(words[i])
            i += 1
        if path[-1:] == ["self"]:
            path.pop()
        out.append((path, path[-1] if path else ""))

    walk(tree.split(), [])
    return out


def public_items(sources: dict[str, Source], root: str) -> dict[tuple[str, int], str]:
    """Items of a library crate that code outside of it can name, with one public path each.

    `root` is the crate's `lib.rs`. The key is the file and the index of the item. The
    walk starts at the root and follows public modules and `pub use`, also with `*` and
    `as`. Methods count when their type or trait does. Names from other crates and items
    made by macros are not seen.
    """
    if root not in sources:
        return {}
    # A module is a file and a scope inside of it.
    Module = tuple[str, str]

    def child(module: Module, name: str) -> Module | None:
        path, scope = module
        inner = f"{scope}::{name}" if scope else name
        if any(i.kind == "mod" and i.scope == scope and i.name == name for i in sources[path].items):
            return path, inner
        base = module_directory(path) + "".join(f"/{part}" for part in scope.split("::") if part)
        for file in (f"{base}/{name}.rs", f"{base}/{name}/mod.rs"):
            if file in sources:
                return file, ""
        return None

    parents: dict[str, Module] = {}
    for file, source in sources.items():
        for line in source.rest:
            if m := MOD_RE.fullmatch(line.text):
                target = child((file, line.scope), m[1])
                if target is not None:
                    parents[target[0]] = (file, line.scope)

    def parent(module: Module) -> Module | None:
        path, scope = module
        return (path, scope.rpartition("::")[0]) if scope else parents.get(path)

    def resolve(module: Module, parts: list[str]) -> Module | None:
        current: Module | None = module
        for k, part in enumerate(parts):
            if current is None:
                return None
            if part == "crate" and k == 0:
                current = (root, "")
            elif part == "super":
                current = parent(current)
            elif part != "self":
                current = child(current, part)
        return current

    found: dict[tuple[str, int], str] = {}
    seen: set[tuple[Module, str]] = set()
    types: dict[str, str] = {}

    def item_at(module: Module, name: str, public: str, depth: int = 0) -> None:
        """Mark the item that `module` calls `name`, its own or a re-exported one."""
        path, scope = module
        for index, item in enumerate(sources[path].items):
            if item.scope == scope and item.name == name and not item.test and item.kind not in ("impl", "mod"):
                found.setdefault((path, index), public)
                if item.kind in ("struct", "enum", "union", "trait", "type"):
                    types.setdefault(name, public)
        for line in sources[path].rest:
            if depth > 12 or line.scope != scope or not (m := USE_RE.fullmatch(line.text)):
                continue
            for parts, given in use_paths(m[1]):
                *head, last = parts or [""]
                if given in (name, "*") and (owner := resolve(module, head)) not in (None, module):
                    item_at(owner, name if last == "*" else last, public, depth + 1)

    def visit(module: Module, public: str, depth: int = 0) -> None:
        if (module, public) in seen or depth > 12:
            return
        seen.add((module, public))
        path, scope = module

        def join(name: str) -> str:
            return f"{public}::{name}" if public else name

        for item in sources[path].items:
            if item.scope != scope or item.test or not VISIBLE_RE.match(item.signature):
                continue
            if item.kind == "mod":
                visit((path, f"{scope}::{item.name}" if scope else item.name), join(item.name), depth + 1)
            elif item.kind != "impl":
                item_at(module, item.name, join(item.name))
        for line in sources[path].rest:
            if line.scope != scope:
                continue
            if VISIBLE_RE.match(line.text) and (m := MOD_RE.fullmatch(line.text)):
                target = child(module, m[1])
                if target is not None:
                    visit(target, join(m[1]), depth + 1)
            elif m := USE_RE.fullmatch(line.text):
                for parts, name in use_paths(m[1]):
                    *head, last = parts or [""]
                    owner = resolve(module, head)
                    if owner is None:
                        continue
                    if last == "*":
                        visit(owner, public, depth + 1)
                        continue
                    inner = child(owner, last)
                    if inner is not None:
                        visit(inner, join(name), depth + 1)
                    item_at(owner, last, join(name))

    visit((root, ""), "")
    for path, source in sources.items():
        owners = {
            "::".join(x for x in (i.scope, i.name) if x): i for i in source.items if i.kind in ("impl", "trait")
        }
        for index, item in enumerate(source.items):
            owner = owners.get(item.scope)
            if item.test or owner is None or item.kind in CONTAINERS:
                continue
            target = re.sub(r"[<\[(&].*", "", owner.name.rsplit(" for ", 1)[-1])
            inherent = owner.kind == "impl" and " for " not in owner.name
            if target in types and (owner.kind == "trait" or (inherent and VISIBLE_RE.match(item.signature))):
                found.setdefault((path, index), f"{types[target]}::{item.name}")
    return found
