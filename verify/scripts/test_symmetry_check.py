#!/usr/bin/env python3
"""Unit tests for `symmetry-check.py`.

Run:
  python3 -I verify/scripts/test_symmetry_check.py
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

SCRIPT = pathlib.Path(__file__).resolve().with_name("symmetry-check.py")
spec = importlib.util.spec_from_file_location("symmetry_check", SCRIPT)
assert spec and spec.loader
sym = importlib.util.module_from_spec(spec)
sys.modules["symmetry_check"] = sym
spec.loader.exec_module(sym)

A = "crates/arks-x/src/a.rs"
B = "crates/arks-x/src/b.rs"
OWN = "crates/arks-x/src/feature.rs"
EXT = "crates/arks-x/src/line_ext.rs"


def line(**files: str) -> "sym.Line":
    names = {"a": A, "b": B, "own": OWN, "ext": EXT, "lib": "crates/arks-x/src/lib.rs"}
    return sym.Line({names[k]: v for k, v in files.items()})


def judge(which: str, before: "sym.Line", after: "sym.Line", other: "sym.Line", rows=None, body: str = "") -> list[str]:
    return sym.check(which, before, after, other, rows or {}, sym.read_body(body))[0]


def row(path: str, item: str, reason: str) -> dict:
    return {(path, item): sym.Row(path.split("/src/")[1], item, "signature", reason)}


class Steps(unittest.TestCase):
    def step(self, one: "sym.Line", two: "sym.Line") -> int | None:
        return sym.Comparison(one, two).step(1, 0)

    def test_each_step(self) -> None:
        mine = line(a="fn f(x: u8) { 1 }")
        self.assertEqual(self.step(mine, line(a="// c\nfn f(x: u8) {\n    1 }")), sym.EQUAL)
        self.assertEqual(self.step(mine, line(a="fn f(x: u8) { 2 }")), sym.SIGNATURE)
        self.assertEqual(self.step(mine, line(a="fn f(x: u8, y: u8) { 1 }")), sym.NAME)
        self.assertEqual(self.step(mine, line(b="fn f(x: u8) { 1 }")), sym.ELSEWHERE)
        self.assertEqual(self.step(mine, line(a="fn g(x: u8) { 1 }")), sym.NONE)

    def test_visibility_is_part_of_the_signature(self) -> None:
        self.assertEqual(self.step(line(a="pub fn f() {}"), line(a="pub(crate) fn f() {}")), sym.NAME)

    def test_the_partner_in_another_file(self) -> None:
        def files(**texts: str) -> "sym.Line":
            return sym.Line({f"crates/arks-x/src/{k.replace('__', '/')}.rs": v for k, v in texts.items()})

        one = files(net="fn f(a: u8) { 1 }")
        for others, expected in (
            ({"io": "fn f(b: u8) { 9 }", "net__mod": "fn f(b: u8) { 8 }"}, "net/mod"),
            ({"io": "fn f(a: u8) { 9 }", "net__mod": "fn f(b: u8) { 8 }"}, "io"),
            ({"io": "fn f(a: u8) { 9 }", "zoo": "fn f(a: u8) { 1 }"}, "zoo"),
        ):
            c = sym.Comparison(one, files(**others))
            self.assertEqual(c.two[c.of_one[0][0]].path, f"crates/arks-x/src/{expected}.rs")

    def test_variants_of_a_name_find_their_partner(self) -> None:
        one = line(a="#[cfg(unix)] fn f() { 1 }\n#[cfg(windows)] fn f() { 2 }")
        two = line(a="#[cfg(windows)] fn f() { 2 }\n#[cfg(unix)] fn f() { 3 }")
        c = sym.Comparison(one, two)
        self.assertEqual([c.step(1, k) for k in (0, 1)], [sym.SIGNATURE, sym.EQUAL])
        self.assertEqual(sorted(r.item for r in sym.difference_rows(c).values()), ["fn f #[cfg(unix)]"])

    def test_items_of_2x_only_count_in_shared_files(self) -> None:
        c = sym.Comparison(line(a="fn f() {}"), line(a="fn f() {} fn g() {}", own="fn h() {}"))
        self.assertEqual([r.item for r in sym.difference_rows(c).values()], ["fn g"])

    def test_lines_for_modules_of_2x_are_no_difference(self) -> None:
        one = line(lib="mod a;\npub use a::x;", a="")
        two = line(lib="mod a;\n/// Doc.\npub mod feature;\npub use a::x;\npub use feature::{y, z};", a="", own="fn y() {}")
        c = sym.Comparison(one, two)
        self.assertEqual(sym.difference_rows(c), {})
        self.assertTrue(c.file_state("crates/arks-x/src/lib.rs").startswith("equal without"))
        two = line(lib="mod a;\npub use a::{w, x};", a="")
        self.assertEqual([r.item for r in sym.difference_rows(sym.Comparison(one, two)).values()], ["lines"])


class Check(unittest.TestCase):
    equal = line(a="fn f() { 1 } fn g() { 1 }")
    changed = line(a="fn f() { 2 } fn g() { 1 }")

    def test_an_item_that_goes_down_fails_on_both_lines(self) -> None:
        for which in ("v1.0", "v2.0"):
            found = judge(which, self.equal, self.changed, self.equal)
            self.assertEqual(found, [f"{A}: fn f: was equal, is now signature."])

    def test_a_pair_or_a_lasting_reason_lets_it_go_down(self) -> None:
        for body in ("Text.\n\nSymmetry-Pair: #12\n", "Symmetry-Pair: follows"):
            self.assertEqual(judge("v2.0", self.equal, self.changed, self.equal, body=body), [])
        self.assertNotEqual(judge("v2.0", self.equal, self.changed, self.equal, body="Symmetry-Pair: soon"), [])
        for reason in ("behaviour of 1.x: index v2", "pending pair #7", "deferred"):
            self.assertEqual(judge("v2.0", self.equal, self.changed, self.equal, row(A, "fn f", reason)), [])

    def test_the_second_half_and_a_merge_over_there_pass(self) -> None:
        self.assertEqual(judge("v1.0", self.equal, self.changed, self.changed), [])
        other = line(a="fn f() { 1 } fn g() { 9 }")
        self.assertEqual(judge("v1.0", self.equal, line(a="fn f() { 1 } fn g() { 1 }\n// c"), other), [])

    def test_a_changed_difference_needs_its_reason_only(self) -> None:
        other = line(a="fn f() { 3 } fn g() { 3 }")
        self.assertEqual(len(judge("v2.0", self.equal, self.changed, other)), 1)
        self.assertNotEqual(judge("v2.0", self.equal, self.changed, other, row(A, "fn f", sym.UNCLASSIFIED)), [])
        self.assertEqual(judge("v2.0", self.equal, self.changed, other, row(A, "fn f", "deferred")), [])

    def test_a_change_towards_the_other_line_is_not_asked(self) -> None:
        other = line(a="fn f() { a(); b(); c(); }")
        before = line(a="fn f() { a(); b(); }")
        self.assertEqual(judge("v1.0", before, line(a="fn f() { a(); b(); c(1); }"), other), [])
        self.assertEqual(len(judge("v1.0", before, line(a="fn f() { a(); }"), other)), 1)

    def test_an_item_that_climbs_is_not_asked(self) -> None:
        other = line(a="fn f(x: u8) { 3 } fn g() { 1 }")
        self.assertEqual(judge("v1.0", self.equal, line(a="fn f(x: u8) { 2 } fn g() { 1 }"), other), [])

    def test_a_new_item_in_a_shared_file_of_2x(self) -> None:
        after = line(a="fn f() { 1 } fn g() { 1 } fn h() {}")
        self.assertIn("new in a file that 1.x has too", judge("v2.0", self.equal, after, self.equal)[0])
        self.assertNotEqual(judge("v2.0", self.equal, after, self.equal, row(A, "fn h", "deferred")), [])
        self.assertEqual(judge("v2.0", self.equal, after, self.equal, body="Symmetry-Pair: #3"), [])
        self.assertEqual(judge("v2.0", self.equal, line(a="fn f() { 1 } fn g() { 1 }", own="fn h() {}"), self.equal), [])

    def test_moving_a_2x_item_out_of_a_shared_file_passes(self) -> None:
        before = line(a="fn f() { 1 } fn g() { 1 } fn h() {}", own="")
        self.assertEqual(judge("v2.0", before, line(a="fn f() { 1 } fn g() { 1 }", own="fn h() {}"), self.equal), [])

    def test_a_connecting_file_is_exempt(self) -> None:
        before, other = line(ext="fn f() {}"), line(ext="fn f() {}")
        self.assertEqual(judge("v2.0", before, line(ext="fn f() { 1 } fn g() {}"), other), [])

    def test_a_removed_item(self) -> None:
        after = line(a="fn f() { 1 }")
        self.assertIn("removed here", judge("v2.0", self.equal, after, self.equal)[0])
        self.assertEqual(judge("v2.0", self.equal, after, self.equal, body="Symmetry-Pair: follows"), [])
        self.assertEqual(judge("v2.0", self.equal, after, after), [])

    def test_a_rename_is_stated(self) -> None:
        before, other = line(a="fn old() { 1 }"), line(a="fn new() { 2 }")
        after = line(a="fn new() { 1 }")
        self.assertIn("new, and differs", judge("v1.0", before, after, other)[0])
        body = "Symmetry-Rename: arks-x: old -> new"
        self.assertEqual(judge("v1.0", before, after, other, body=body), [])
        self.assertIn("no such change", judge("v1.0", before, before, other, body=body)[0])

    def test_public_api_is_only_a_reason_for_a_reachable_item(self) -> None:
        def lib(value: int, public: str = "pub ") -> "sym.Line":
            return line(lib=f"{public}fn f() {{ {value} }}")

        path = "crates/arks-x/src/lib.rs"
        rows = row(path, "fn f", "public API")
        self.assertEqual(judge("v2.0", lib(1), lib(2), lib(1), rows), [])
        found = judge("v2.0", lib(1, ""), lib(2, ""), lib(1, ""), rows)
        self.assertIn("not reachable", found[0])

    def test_a_changed_public_item_is_noted(self) -> None:
        before, after = line(lib="pub fn f() {}"), line(lib="pub fn f(x: u8) {}")
        _, notices = sym.check("v1.0", before, after, after, {}, sym.read_body(""))
        self.assertIn("rule Y4", notices[0])


class List(unittest.TestCase):
    def test_reasons_survive_an_update_and_a_move(self) -> None:
        one = line(a="fn f() { 1 } fn g() { 1 }")
        first = sym.updated_list(sym.Comparison(one, line(a="fn f() { 2 } fn g() { 1 }")), {}, None)
        self.assertEqual([r.reason for r in first.values()], [sym.UNCLASSIFIED])
        named = {k: r._replace(reason="behaviour of 1.x: text") for k, r in first.items()}
        moved = sym.Comparison(line(b="fn f() { 1 }"), line(b="fn f() { 2 }"))
        again = sym.updated_list(moved, named, None)
        self.assertEqual([(k[0], r.reason) for k, r in again.items()], [(B, "behaviour of 1.x: text")])
        self.assertEqual(sym.updated_list(sym.Comparison(one, one), named, None), {})
        self.assertEqual(sym.updated_list(sym.Comparison(one, one), named, set()), named)

    def test_only_known_reasons(self) -> None:
        good = "# c\na.rs\tfn f\tname\tpending pair #4\na.rs\tfn g\tname\tdeferred\n"
        self.assertEqual(len(sym.parse_list({"x/arks-x.tsv": good})), 2)
        for reason in ("because", "pending pair", "2.x feature", ""):
            with self.assertRaises(SystemExit):
                sym.parse_list({"x/arks-x.tsv": f"a.rs\tfn f\tname\t{reason}\n"})


class Report(unittest.TestCase):
    def test_open_pairs(self) -> None:
        pulls = [
            sym.Pull(1, "merged", "Symmetry-Pair: follows"),
            sym.Pull(2, "merged", "Symmetry-Pair: follows"),
            sym.Pull(3, "merged", "Symmetry-Pair: #2"),
            sym.Pull(4, "merged", "Symmetry-Pair: #5"),
            sym.Pull(5, "open", ""),
            sym.Pull(6, "open", "Symmetry-Pair: #1"),
            sym.Pull(7, "closed", "Symmetry-Pair: follows"),
        ]
        rows = {**row(A, "fn f", "pending pair #3"), **row(A, "fn g", "pending pair #5")}
        self.assertEqual(
            sym.open_pairs(pulls, rows),
            ["#1: #6 (open)", "#4: #5 (open)", f"`{A}`: fn f: pending pair #3 is merged"],
        )

    def test_stale_missing_and_changed_rows(self) -> None:
        c = sym.Comparison(line(a="fn f() { 1 } fn g() { 1 }"), line(a="fn f(x: u8) { 1 } fn g() { 2 }"))
        rows = {**row(A, "fn f", "deferred"), **row(A, "fn gone", "deferred")}
        text = sym.report_text(c, rows, None)
        self.assertTrue(text.startswith(sym.REPORT_MARKER))
        self.assertIn(f"equal or gone: 1\n\n- `{A}`: fn gone\n", text)
        self.assertIn(f"without a row: 1\n\n- `{A}`: fn g\n", text)
        self.assertIn("fn f: signature, now name", text)
        self.assertNotIn("Open pairs", text)

    def test_one_issue_is_kept(self) -> None:
        for numbers, verb in (("", "create"), ("7\n9\n", "edit")):
            calls = []

            def fake(*args: str, stdin: str | None = None) -> str:
                calls.append((args, stdin))
                return numbers if args[0] == "api" else ""

            with mock.patch.object(sym, "gh", fake):
                sym.keep_issue("o/r", "text")
            self.assertEqual((calls[1][0][:2], calls[1][1]), (("issue", verb), "text"))
            self.assertEqual(calls[1][0][2], "7" if numbers else "-R")


class Commands(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = pathlib.Path(directory.name)
        self.git("init", "-q", "-b", "v1")
        self.write(A, "fn f() { 1 }\nfn g() { 1 }\n")
        self.commit()
        self.git("checkout", "-q", "-b", "v2")
        self.write(A, "fn f() { 2 }\nfn g() { 1 }\nfn h() {}\n")
        self.commit()

    def git(self, *args: str) -> None:
        identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "core.hooksPath="]
        subprocess.run(["git", "-C", str(self.root), *identity, *args], check=True, stdout=subprocess.DEVNULL)

    def write(self, path: str, text: str) -> None:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8", newline="\n")

    def commit(self) -> None:
        self.git("add", "--", ".")
        self.git("commit", "-q", "--allow-empty", "-m", "c")

    def run_it(self, *args: str, body: str = "") -> tuple[int, str]:
        out = io.StringIO()
        with (
            mock.patch.dict(os.environ, {"PR_BODY": body}),
            contextlib.redirect_stdout(out),
            contextlib.redirect_stderr(out),
        ):
            code = sym.main(["--root", str(self.root), *args])
        return code, out.getvalue()

    def test_from_the_list_to_a_failing_change(self) -> None:
        self.assertIn("2 rows: not classified yet 2", self.run_it("update", "--other", "v1")[1])
        file = self.root / sym.LIST_DIR / "arks-x.tsv"
        text = file.read_text(encoding="utf-8")
        self.assertIn("a.rs\tfn f\tsignature\tnot classified yet\n", text)
        self.assertIn("a.rs\tfn h\tonly 2.x\tnot classified yet\n", text)
        self.commit()
        check = ("check", "--line", "v2.0", "--base", "HEAD", "--other", "v1")
        self.assertEqual(self.run_it(*check)[0], 0)
        self.write(A, "fn f() { 2 }\nfn g() { 2 }\nfn h() {}\n")
        code, out = self.run_it(*check)
        self.assertEqual(code, 1)
        self.assertIn("fn g: was equal, is now signature", out)
        self.assertIn("Symmetry-Pair: #<number>", out)
        self.assertEqual(self.run_it(*check, body="Symmetry-Pair: #1")[0], 0)
        self.run_it("update", "--other", "v1", "--base", "HEAD")
        file.write_bytes(file.read_bytes().replace(b"fn g\tsignature\tnot classified yet", b"fn g\tsignature\tdeferred"))
        self.assertEqual(self.run_it(*check)[0], 0)
        self.assertEqual(self.run_it("check", "--line", "main", "--base", "HEAD", "--other", "v1")[0], 0)

    def test_numbers_and_next(self) -> None:
        _, out = self.run_it("count", "v1", "v2", "--crates", "--list")
        self.assertIn("50.0%", out)
        self.assertIn(f"different\t{A}", out)
        _, out = self.run_it("next", "v1", "v2", "arks-x")
        self.assertEqual(out.splitlines(), [f"body       {A}: fn f (2 words)", f"only 2.x   {A}: fn h"])


if __name__ == "__main__":
    unittest.main()
