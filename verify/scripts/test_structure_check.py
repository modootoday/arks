#!/usr/bin/env python3
"""Unit tests for `structure-check.py` on small repositories.

Run:
  python3 -I verify/scripts/test_structure_check.py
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

SCRIPT = pathlib.Path(__file__).resolve().with_name("structure-check.py")
spec = importlib.util.spec_from_file_location("structure_check", SCRIPT)
assert spec and spec.loader
check = importlib.util.module_from_spec(spec)
sys.modules["structure_check"] = check
spec.loader.exec_module(check)

RINGS = "| `arks-a` | 0 | Inner |\n| `arks-b` | 6 | Outer |\n"
LIB = "crates/arks-a/src/lib.rs"


def lines(n: int, prefix: str = "V") -> str:
    """`n` lines without a repeated run of tokens."""
    return "".join(f"pub const {prefix}{i}: u32 = {i};\n" for i in range(n))


def function(name: str, n: int) -> str:
    """A function of `n` lines."""
    body = "".join(f"    let {name}_{i} = {i};\n" for i in range(n - 2))
    return f"fn {name}() {{\n{body}}}\n"


class Repo:
    def __init__(self, root: pathlib.Path) -> None:
        self.root = root
        self.git("init", "-q", "-b", "main")
        self.write(check.RING_TABLE, RINGS)
        self.manifest("arks-a")
        self.manifest("arks-b", "arks-a = { path = '../arks-a' }\n")
        self.write(LIB, lines(3))

    def git(self, *args: str) -> None:
        identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "core.hooksPath="]
        subprocess.run(["git", "-C", str(self.root), *identity, *args], check=True, stdout=subprocess.DEVNULL)

    def write(self, path: str, text: str) -> None:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8", newline="\n")

    def manifest(self, name: str, dependencies: str = "") -> None:
        text = f"[package]\nname = '{name}'\nversion = '0.0.0'\n[dependencies]\n{dependencies}"
        self.write(f"crates/{name}/Cargo.toml", text)

    def rows(self) -> dict[tuple[str, str], int]:
        return check.parse_baseline((self.root / check.BASELINE).read_text(encoding="utf-8"))

    def set_rows(self, rows: dict[tuple[str, str], int]) -> None:
        self.write(check.BASELINE, check.format_baseline(rows))

    def run(self, *args: str, body: str = "") -> tuple[int, str]:
        out = io.StringIO()
        with mock.patch.dict(os.environ, {"PR_BODY": body}), contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            code = check.main(["--root", str(self.root), *args])
        return code, out.getvalue()

    def commit(self, *, update: bool = True) -> None:
        """Commit the current state as the base."""
        if update:
            self.run("--update")
        self.git("add", "--", ".")
        self.git("commit", "-q", "--allow-empty", "-m", "base")


class StructureCheck(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repo = Repo(pathlib.Path(directory.name))

    def passes(self, *args: str) -> str:
        code, out = self.repo.run("--base", "HEAD", *args)
        self.assertEqual(code, 0, out)
        return out

    def fails(self, *args: str) -> str:
        code, out = self.repo.run("--base", "HEAD", *args)
        self.assertEqual(code, 1, out)
        return out

    def assert_refused(self, text: str) -> None:
        """The violation fails, and writing the baseline is no way through."""
        out = self.fails()
        self.assertIn(text, out)
        self.assertIn("Change the code first", out)
        self.assertIn("The baseline may not be raised", self.fails("--update"))
        self.assertIn("The baseline may not be raised", self.fails())

    def test_a_clean_tree_passes(self) -> None:
        self.repo.commit()
        self.assertEqual(self.repo.rows(), {})
        self.passes()

    def test_a_missing_baseline_fails_with_the_command(self) -> None:
        self.repo.commit(update=False)
        self.assertIn("structure-check.py --update", self.fails())

    def test_a_new_violation_of_each_kind_fails(self) -> None:
        run = "".join(f"x{i} += {i};\n" for i in range(40))
        cases = {
            "file": lambda: self.repo.write(LIB, lines(1001)),
            "function": lambda: self.repo.write(LIB, function("long", 151)),
            "duplicate": lambda: self.repo.write(LIB, f"fn a() {{\n{run}}}\nfn b() {{\n{run}}}\n"),
            "dependency": lambda: self.repo.manifest("arks-a", "arks-b = { path = '../arks-b' }\n"),
            "name": lambda: self.repo.write("crates/arks-a/src/path_utils.rs", "pub fn f() {}\n"),
        }
        self.assertEqual(sorted(cases), sorted(check.KINDS))
        self.repo.commit()
        for kind, change in cases.items():
            with self.subTest(kind):
                change()
                self.assert_refused(f"FAIL {kind}: ")
                self.repo.git("checkout", "-q", "--", ".")
                self.repo.git("clean", "-q", "-f", "--", "crates")
        self.passes()

    def test_a_crate_without_a_ring_fails(self) -> None:
        self.repo.commit()
        self.repo.manifest("arks-c")
        self.assert_refused("arks-c has no ring")

    def test_a_grown_violation_fails(self) -> None:
        self.repo.write(LIB, lines(1100))
        self.repo.commit()
        self.repo.write(LIB, lines(1101))
        self.assert_refused("Now 1150, baseline 1100")

    def test_growth_within_the_step_passes(self) -> None:
        self.repo.write(LIB, lines(1060))
        self.repo.commit()
        self.repo.write(LIB, lines(1100))
        self.passes()

    def test_a_removed_or_shrunk_violation_whose_row_stayed_fails(self) -> None:
        for size, text in ((900, "shrunk to nothing"), (1100, "shrunk to 1100")):
            with self.subTest(size):
                self.repo.write(LIB, lines(1400))
                self.repo.commit()
                self.repo.write(LIB, lines(size))
                out = self.fails()
                self.assertIn(text, out)
                self.assertIn("--base HEAD --update", out)
                self.passes("--update")

    def test_a_moved_file_passes_once_recorded(self) -> None:
        self.repo.write("crates/arks-a/src/big.rs", lines(1200) + function("long", 200))
        self.repo.commit()
        self.repo.git("mv", "crates/arks-a/src/big.rs", LIB.replace("lib", "large"))
        self.assertIn("was moved", self.fails())
        self.passes("--update")
        self.passes()

    def test_a_file_split_into_long_parts_passes_once_recorded(self) -> None:
        self.repo.write("crates/arks-a/src/big.rs", lines(1200, "A") + lines(1200, "B"))
        self.repo.commit()
        (self.repo.root / "crates/arks-a/src/big.rs").unlink()
        self.repo.write("crates/arks-a/src/big/mod.rs", lines(1200, "A"))
        self.repo.write("crates/arks-a/src/big/rest.rs", lines(1200, "B"))
        self.passes("--update")

    def test_moved_duplicates_pass_and_a_further_copy_fails(self) -> None:
        run = "".join(f"x{i} += {i};\n" for i in range(40))
        copy = f"fn a() {{\n{run}}}\n"
        self.repo.write("crates/arks-a/src/one.rs", copy)
        self.repo.write("crates/arks-a/src/two.rs", copy)
        self.repo.commit()
        self.repo.git("mv", "crates/arks-a/src/two.rs", "crates/arks-a/src/three.rs")
        self.passes("--update")
        self.repo.commit()
        self.repo.write("crates/arks-a/src/two.rs", copy)
        self.assertIn("duplicate: crates/arks-a/src/two.rs", self.fails("--update"))

    def test_a_mismatch_of_the_base_only_notifies(self) -> None:
        self.repo.commit()
        self.repo.write(LIB, lines(1100))
        self.repo.commit(update=False)
        self.repo.write("crates/arks-b/src/lib.rs", lines(2))
        self.assertIn("notice: already so in the base: file", self.passes())
        self.repo.write(LIB, lines(1200))
        self.fails()
        self.repo.write(LIB, lines(1100))
        self.passes("--update")
        self.assertEqual(self.repo.rows(), {("file", LIB): 1100})

    def test_a_stale_row_of_the_base_only_notifies(self) -> None:
        self.repo.commit()
        self.repo.set_rows({("file", LIB): 1100})
        self.repo.commit(update=False)
        self.assertIn("notice", self.passes())

    def test_a_row_added_by_hand_fails(self) -> None:
        self.repo.write(LIB, lines(1100))
        self.repo.commit()
        self.repo.write(LIB, lines(1300))
        self.repo.set_rows({("file", LIB): 1300})
        self.assertIn("(1100 to 1300)", self.fails())

    def test_a_row_is_raised_with_a_reason(self) -> None:
        self.repo.write(LIB, function("long", 200))
        self.repo.commit()
        self.repo.write(LIB, function("longer", 210))
        reason = f"Text.\n\nStructure-Raise: function {LIB}::longer: renamed, one line for the fix\n"
        self.assertIn("Structure-Raise: <kind> <item>: <reason>", self.fails())
        code, out = self.repo.run("--base", "HEAD", body=reason)
        self.assertEqual(code, 1)
        self.assertIn("To record this", out)
        self.assertEqual(self.repo.run("--base", "HEAD", "--update", body=reason)[0], 0)
        self.assertIn("raised from none to 250", self.repo.run("--base", "HEAD", body=reason)[1])
        self.assertIn("without a reason", self.fails())
        self.assertIn("without a reason", self.repo.run("--base", "HEAD", body=f"Structure-Raise: function {LIB}::longer:")[1])
        self.assertIn("without a reason", self.repo.run("--base", "HEAD", body=f"<!--\n{reason}-->")[1])
        self.passes("--merged")

    def test_the_baseline_is_sorted_and_has_no_line_numbers(self) -> None:
        self.repo.write(LIB, "impl Foo {\n" + function("z", 160) + function("a", 160) + "}\n")
        self.repo.commit()
        before = (self.repo.root / check.BASELINE).read_bytes()
        rows = [line for line in before.decode().splitlines() if not line.startswith("#")]
        self.assertEqual(rows, sorted(rows))
        self.assertEqual(rows, [f"function\t{LIB}::Foo::{n}\t200" for n in "az"])
        self.repo.write(LIB, "\n" * 20 + (self.repo.root / LIB).read_text(encoding="utf-8"))
        self.passes("--update")
        self.assertEqual((self.repo.root / check.BASELINE).read_bytes(), before)

    def test_a_conflict_in_the_baseline_names_the_way_out(self) -> None:
        with self.assertRaisesRegex(SystemExit, "(?s)Do not edit rows: run this.*replay your commits"):
            check.parse_baseline("<<<<<<< HEAD\nfile\tx\t1050\n=======\nfile\tx\t1100\n>>>>>>> b\n")

    def test_a_malformed_baseline_is_an_error(self) -> None:
        for text in ("file\tx\n", "size\tx\t3\n", "file\tx\tmany\n"):
            with self.assertRaises(ValueError):
                check.parse_baseline(text)


class Scanner(unittest.TestCase):
    def names(self, text: str) -> list[tuple[str, int, int]]:
        return [tuple(f) for f in check.scan(text).functions]

    def test_braces_in_literals_and_comments_do_not_count(self) -> None:
        text = (
            "fn f<'a>(x: &'a str) -> char {\n"
            '    let _ = ("}", r#"}"}"#, b"\\"}", \'}\', \'\\\'\', b\'{\');\n'
            "    // }\n    /* } /* } */ } */\n    '{'\n}\nfn g() {}\n"
        )
        self.assertEqual(self.names(text), [("f", 1, 6), ("g", 7, 7)])

    def test_signatures_and_owners(self) -> None:
        text = (
            "trait T { fn no_body(&self) -> [u8; 4]; fn d(&self) {} }\n"
            "impl<X> T for S<X>\nwhere X: Fn(u8) -> u8 {\n"
            "    fn m(&self, a: [u8; 2], f: fn(u8)) -> impl Sized {}\n}\n"
            "mod inner { fn n() { fn nested() {} } }\n"
        )
        names = [n for n, _, _ in self.names(text)]
        self.assertEqual(len(names), 4)
        self.assertEqual([n.rsplit("::", 1)[-1] for n in names], ["d", "m", "nested", "n"])
        self.assertEqual(names[2:], ["inner::n::nested", "inner::n"])

    def test_test_code_is_left_out(self) -> None:
        source = (
            lines(10)
            + "#[cfg(test)]\nmod checks;\n#[cfg(test)]\nmod tests {\n"
            + lines(1500, "T")
            + "}\n#[test]\n"
            + function("long", 400)
        )
        tree = check.Tree(
            {
                "crates/arks-a/src/x.rs": source,
                "crates/arks-a/src/x/checks.rs": lines(1500, "C"),
                "crates/arks-a/src/y/tests.rs": lines(1500, "Y"),
                "crates/arks-a/src/checks.rs": lines(1500, "Z"),
            },
            {},
            RINGS,
            None,
        )
        rows = check.measure(tree, {}).rows
        self.assertEqual(rows, {("file", "crates/arks-a/src/checks.rs"): 1500})

    def test_a_test_attribute_ends_with_its_element(self) -> None:
        for element in (
            "struct S {\n    #[cfg(test)]\n    calls: u32,\n}\n",
            "struct S {\n    #[cfg(test)]\n    pub(crate) calls: [u8; 3]\n}\n",
            "enum E {\n    A,\n    #[cfg(test)]\n    B(u8),\n}\n",
            "enum E {\n    #[cfg(test)]\n    B { x: u8 }\n}\n",
            "fn m() {\n    match 1 {\n        #[cfg(test)]\n        A => a(1),\n        _ => {}\n    }\n}\n",
            "fn m() {\n    match 1 {\n        #[cfg(test)]\n        S { a, b } => {\n            a\n        }\n        _ => {}\n    }\n}\n",
            "fn m() {\n    #[cfg(test)]\n    let x = S { a: 1 };\n}\n",
        ):
            with self.subTest(element):
                scan = check.scan(element + function("long", 1200))
                start = element.count("\n") + 1
                self.assertEqual(scan.functions[-1], ("long", start, start + 1199))
                self.assertEqual(len(scan.tests), 1)
                self.assertLess(scan.tests[0][1], start)

    def test_a_test_attribute_covers_its_item(self) -> None:
        for item in ("pub(crate) fn f<A, B>(a: A, b: B) {\n    a\n}\n", "impl<A, B> S<A, B> {\n    fn f() {}\n}\n"):
            self.assertEqual(check.scan("#[cfg(test)]\n" + item).tests, [(1, item.count("\n") + 1)])

    def test_dependency_tables(self) -> None:
        manifest = (
            "[package]\nname='arks-a'\n[dev-dependencies]\narks-b={workspace=true}\n"
            "[target.'cfg(unix)'.dependencies]\nx={package='arks-b',path='../b'}\n"
        )
        manifests = {"a": manifest, "b": "[package]\nname='arks-b'\n"}
        self.assertIn(("arks-a", "arks-b"), check.workspace_edges(manifests))
        manifests["a"] = manifest.split("[target", 1)[0]
        self.assertNotIn(("arks-a", "arks-b"), check.workspace_edges(manifests))


if __name__ == "__main__":
    unittest.main()
