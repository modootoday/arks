#!/usr/bin/env python3
"""Unit tests for `rust_source.py`: tokens, items and what is public.

Run:
  python3 -I verify/scripts/test_rust_source.py
"""

from __future__ import annotations

import importlib.util
import pathlib
import sys
import unittest

SCRIPT = pathlib.Path(__file__).resolve().with_name("rust_source.py")
spec = importlib.util.spec_from_file_location("rust_source", SCRIPT)
assert spec and spec.loader
rust = importlib.util.module_from_spec(spec)
sys.modules["rust_source"] = rust
spec.loader.exec_module(rust)


def labels(text: str) -> list[str]:
    return [rust.label(i) for i in rust.read(text).items if not i.test]


def one(text: str):
    items = rust.read(text).items
    assert len(items) == 1, items
    return items[0]


class Tokens(unittest.TestCase):
    def test_literals_and_comments(self) -> None:
        text = "a('}', '\\'', b'{', \"\\\"}\", r#\"\"}\"#, 'life) /* } /* } */ } */ // }\n b"
        words = [t.text for t in rust.tokenize(text)]
        expected = ["a", "(", "'}'", ",", "'\\''", ",", "b'{'", ",", '"\\"}"', ",", 'r#""}"#', ",", "'life", ")", "b"]
        self.assertEqual(words, expected)
        self.assertEqual(rust.tokenize(text)[-1].line, 2)


class Items(unittest.TestCase):
    def test_kinds(self) -> None:
        text = (
            "pub fn a() {} struct B; pub(crate) struct C(u8); struct D { x: u8 } enum E { F }\n"
            "union U { a: u8 } type T = [u8; 4]; const K: &[u8] = &{ [1; 2] }; static mut S: u8 = 0;\n"
            "macro_rules! m { () => { fn no() {} }; } trait W { type A; const N: u8 = 1; fn w(&self); }\n"
            'pub(in crate::x) const unsafe extern "C" fn q() {} async fn r() {}\n'
        )
        self.assertEqual(
            labels(text),
            ["fn a", "struct B", "struct C", "struct D", "enum E", "union U", "type T", "const K", "static S"]
            + ["macro m", "trait W", "type W::A", "const W::N", "fn W::w", "fn q", "fn r"],
        )
        self.assertEqual(rust.read(text).rest, [])

    def test_signature_and_body(self) -> None:
        item = one("#[inline]\npub fn f<const N: usize>(a: [u8; N], g: fn(u8) -> u8) -> [u8; { 2 }]\nwhere u8: Copy {\n    a }")
        self.assertEqual(item.attributes, "# [ inline ]")
        self.assertTrue(item.signature.startswith("pub fn f < const N"))
        self.assertTrue(item.signature.endswith("where u8 : Copy"))
        self.assertEqual(item.body, "{ a }")
        item = one("pub const A: u8 = 3;")
        self.assertEqual((item.signature, item.body), ("pub const A : u8", "= 3 ;"))

    def test_impl_headers_have_one_name(self) -> None:
        same = [
            "impl<'a> fmt::Display for Wrap<'a> {}",
            "impl std::fmt::Display for Wrap<'_> {}",
            "impl<'x> ::core::fmt::Display for self::Wrap<'x> where Self: Sized {}",
        ]
        self.assertEqual({one(t).name for t in same}, {"Display for Wrap"})
        self.assertEqual(one("impl<'a, T: Fn(u8) -> u8> From<&'a T> for X<'a, T, u8> {}").name, "From<&T> for X<T, u8>")
        self.assertEqual(one("unsafe impl<T> Send for P<T> {}").name, "Send for P<T>")
        self.assertNotEqual(one("impl From<A> for X {}").name, one("impl From<B> for X {}").name)

    def test_scopes_and_variants(self) -> None:
        text = (
            "mod outer { pub mod inner { impl S { fn f(&self) { fn local() {} } } } }\n"
            "#[cfg(unix)] fn g() { 1 }\n#[cfg(not(unix))] fn g() { 2 }\n"
            'extern "C" { fn c(); }\n'
        )
        self.assertEqual(
            labels(text),
            ["mod outer", "mod outer::inner", "impl outer::inner::S", "fn outer::inner::S::f", "fn g", "fn g", "fn extern::c"],
        )
        self.assertEqual(
            [i.cfg for i in rust.read(text).items if i.name == "g"],
            ["# [ cfg ( unix ) ]", "# [ cfg ( not ( unix ) ) ]"],
        )

    def test_lines_outside_of_items(self) -> None:
        text = "#![forbid(unsafe_code)]\nuse a::{b, c};\npub mod x;\nm! { fn no() {} }\nn!(1);\nfn f() {}\nuse d;\n"
        self.assertEqual(
            [line.text for line in rust.read(text).rest],
            ["# ! [ forbid ( unsafe_code ) ]", "use a : : { b , c } ;", "pub mod x ;", "m ! { fn no ( ) { } }", "n ! ( 1 ) ;", "use d ;"],
        )
        self.assertEqual(labels(text), ["fn f"])

    def test_test_code(self) -> None:
        text = "#[test] fn a() {}\n#[cfg(test)] mod checks;\nmod tests { fn b() {} use x; }\n#[cfg(all(test, unix))] use y;\nfn c() {}\n"
        self.assertEqual(labels(text), ["fn c"])
        self.assertEqual(rust.read(text).test_modules, ["checks"])
        self.assertEqual(rust.read(text).rest, [])

    def test_a_wrapped_list_reads_like_one_on_a_line(self) -> None:
        wrapped = "fn f(\n    a: u8,\n    b: u8,\n) {\n    g(\n        a,\n    )\n}"
        self.assertEqual(one(wrapped).text, one("fn f(a: u8, b: u8) { g(a) }").text)

    def test_comments_do_not_change_an_item(self) -> None:
        self.assertEqual(one("/// Doc.\nfn f() { /* a */ 1 }").text, one("fn f() {\n // b\n 1 }").text)


class Public(unittest.TestCase):
    def names(self, files: dict[str, str]) -> set[str]:
        sources = {f"crates/x/src/{p}": rust.read(t) for p, t in files.items()}
        return set(rust.public_items(sources, "crates/x/src/lib.rs").values())

    def test_modules_and_reexports(self) -> None:
        files = {
            "lib.rs": "pub mod open;\nmod hidden;\nmod glob;\npub use hidden::{Kept, deep::Far as Near};\npub use glob::*;\n"
            "pub use std::fmt;\npub fn top() {}\npub(crate) fn inner() {}\n",
            "open.rs": "pub struct S;\nstruct P;\nimpl S { pub fn m(&self) {} fn p(&self) {} }\npub use super::hidden::twice;\n",
            "hidden/mod.rs": "pub mod deep;\npub struct Kept;\npub struct Lost;\nimpl Lost { pub fn m(&self) {} }\npub fn twice() {}\n",
            "hidden/deep.rs": "pub enum Far { A }\nimpl Far { pub fn n() {} }\npub fn unseen() {}\n",
            "glob.rs": "pub trait G { fn g(&self); }\npub fn h() {}\nfn i() {}\npub mod sub { pub fn j() {} }\n",
        }
        self.assertEqual(
            self.names(files),
            {"open::S", "open::S::m", "open::twice", "Kept", "Near", "Near::n", "G", "G::g", "h", "sub::j", "top"},
        )

    def test_a_chain_of_reexports(self) -> None:
        files = {
            "lib.rs": "mod a;\npub use a::{f, T as U};\n",
            "a/mod.rs": "mod b;\npub use b::*;\n",
            "a/b.rs": "pub fn f() {}\npub struct T;\nimpl T { pub fn m() {} }\npub fn unseen() {}\n",
        }
        self.assertEqual(self.names(files), {"f", "U", "U::m"})

    def test_a_program_has_no_public_items(self) -> None:
        sources = {"crates/x/src/main.rs": rust.read("pub fn f() {}")}
        self.assertEqual(rust.public_items(sources, "crates/x/src/lib.rs"), {})


if __name__ == "__main__":
    unittest.main()
