//! Gate G66: Syntax/AST-aware semantic `K-Merge` & symbol span extraction (`tree-sitter`).
//!
//! Spec: `.spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md` §7.1 #2–#3.
//!
//! Verifies all 5 built-in languages (Rust, Python, TypeScript/TSX/JS, Go, JSON):
//! - Disjoint sibling additions at the exact same EOF insertion point (where line-level
//!   3-way merge conflicts) auto-merge cleanly with 0 post-merge syntax errors.
//! - Disjoint edits to different functions/classes/structs/fields/methods merge cleanly.
//! - Disjoint import additions and attribute/decorator preservation (`#[derive(...)]`,
//!   `@cached` / `@logged`, Go grouped imports) merge cleanly.
//! - Overlapping edits to the same function body, delete/modify collisions, and malformed
//!   syntax fail closed (`None`) and fall back cleanly to the `G57` algebraic conflict
//!   lattice (`ConflictManifest` recorded, zero `.jjconflict-*` trees).
//! - `extract_symbols` produces exact `<path>#<kind>:<name>` spans across all 5 languages.
//! - Full `merge_trees_algebraic` integration with `ResolverRegistry::with_ast_merge()`
//!   and `.arks/resolvers.toml` (`"*.rs" = "ast-merge"`).
//! - Byte-for-byte determinism across repeated runs.

use arks_hash::ObjectFormat;
use arks_kinetic::ast_merge::{AstLanguage, SymbolSpan, extract_symbols, merge_ast_semantic};
use arks_kinetic::conflict::{
    ConflictExpr, SameChangePolicy, merge_text_three_way, merge_trees_algebraic,
};
use arks_kinetic::resolvers::{ResolverKind, ResolverRegistry};
use arks_object::{ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_store::{MemoryObjectStore, ObjectStore};
use std::collections::BTreeMap;

fn put_blob(store: &mut MemoryObjectStore, bytes: &[u8]) -> Oid {
    store
        .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
        .expect("put blob")
}

fn put_tree(store: &mut MemoryObjectStore, files: &[(&str, &[u8])]) -> Oid {
    #[derive(Default)]
    struct Dir {
        blobs: BTreeMap<String, Oid>,
        subdirs: BTreeMap<String, Dir>,
    }

    fn insert(dir: &mut Dir, parts: &[&str], oid: Oid) {
        if parts.len() == 1 {
            dir.blobs.insert(parts[0].to_string(), oid);
        } else {
            let sub = dir.subdirs.entry(parts[0].to_string()).or_default();
            insert(sub, &parts[1..], oid);
        }
    }

    fn write_dir(store: &mut MemoryObjectStore, dir: &Dir) -> Oid {
        let mut entries = Vec::new();
        for (name, oid) in &dir.blobs {
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: name.clone(),
                oid: *oid,
            });
        }
        for (name, sub) in &dir.subdirs {
            let sub_oid = write_dir(store, sub);
            entries.push(TreeEntry {
                mode: TreeMode::Tree,
                name: name.clone(),
                oid: sub_oid,
            });
        }
        let tree = Tree { entries };
        let encoded = tree.encode().expect("encode tree");
        store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, encoded),
            )
            .expect("put tree")
    }

    let mut root = Dir::default();
    for (path, bytes) in files {
        let oid = put_blob(store, bytes);
        let parts: Vec<&str> = path.split('/').collect();
        insert(&mut root, &parts, oid);
    }
    write_dir(store, &root)
}

fn collect_tree_paths(
    store: &MemoryObjectStore,
    tree_oid: &Oid,
    prefix: &str,
    out: &mut Vec<String>,
) {
    let raw = store.get(tree_oid).expect("get tree");
    assert_eq!(raw.kind, ObjectKind::Tree);
    let tree = Tree::decode(&raw.payload, OidKind::Sha1).expect("decode tree");
    for entry in tree.entries {
        let full = if prefix.is_empty() {
            entry.name.clone()
        } else {
            format!("{prefix}/{}", entry.name)
        };
        out.push(full.clone());
        if entry.mode == TreeMode::Tree {
            collect_tree_paths(store, &entry.oid, &full, out);
        }
    }
}

fn read_tree_blob(store: &MemoryObjectStore, tree_oid: &Oid, path: &str) -> Vec<u8> {
    let mut cur_oid = *tree_oid;
    let parts: Vec<&str> = path.split('/').collect();
    for (idx, part) in parts.iter().enumerate() {
        let raw = store.get(&cur_oid).expect("get tree");
        let tree = Tree::decode(&raw.payload, OidKind::Sha1).expect("decode tree");
        let entry = tree
            .entries
            .into_iter()
            .find(|e| e.name == *part)
            .expect("entry present");
        if idx + 1 == parts.len() {
            let blob = store.get(&entry.oid).expect("get blob");
            assert_eq!(blob.kind, ObjectKind::Blob);
            return blob.payload;
        }
        cur_oid = entry.oid;
    }
    unreachable!()
}

fn assert_parses_cleanly(path: &str, bytes: &[u8]) {
    let spans = extract_symbols(path, bytes);
    assert!(
        spans.is_ok(),
        "expected merged output for `{path}` to parse with 0 syntax errors, got {:?}\n---\n{}",
        spans.err(),
        String::from_utf8_lossy(bytes)
    );
}

#[test]
fn language_detection_covers_all_supported_extensions() {
    assert_eq!(
        AstLanguage::from_path("src/lib.rs"),
        Some(AstLanguage::Rust)
    );
    assert_eq!(
        AstLanguage::from_path("pkg/app.py"),
        Some(AstLanguage::Python)
    );
    assert_eq!(
        AstLanguage::from_path("web/index.ts"),
        Some(AstLanguage::TypeScript)
    );
    assert_eq!(
        AstLanguage::from_path("web/util.mts"),
        Some(AstLanguage::TypeScript)
    );
    assert_eq!(
        AstLanguage::from_path("web/cjs.cts"),
        Some(AstLanguage::TypeScript)
    );
    assert_eq!(
        AstLanguage::from_path("web/script.js"),
        Some(AstLanguage::TypeScript)
    );
    assert_eq!(
        AstLanguage::from_path("web/mod.mjs"),
        Some(AstLanguage::TypeScript)
    );
    assert_eq!(
        AstLanguage::from_path("web/old.cjs"),
        Some(AstLanguage::TypeScript)
    );
    assert_eq!(
        AstLanguage::from_path("web/App.tsx"),
        Some(AstLanguage::Tsx)
    );
    assert_eq!(
        AstLanguage::from_path("web/Card.jsx"),
        Some(AstLanguage::Tsx)
    );
    assert_eq!(AstLanguage::from_path("cmd/main.go"), Some(AstLanguage::Go));
    assert_eq!(
        AstLanguage::from_path("config.json"),
        Some(AstLanguage::Json)
    );
    assert_eq!(AstLanguage::from_path("README.md"), None);
    assert_eq!(AstLanguage::from_path(".rs"), None);
}

#[test]
fn extract_symbols_all_five_languages_exact_canonical_ids() {
    // 1. Rust
    let rs_src = br#"use std::collections::BTreeMap;

pub const MAX_ITEMS: usize = 64;
static GLOBAL_FLAG: bool = true;
type ItemMap = BTreeMap<String, usize>;

#[derive(Debug)]
pub struct Engine {
    pub id: u64,
}

pub enum State {
    Idle,
    Active,
}

pub trait Runner {
    fn start(&self);
}

impl Engine {
    pub fn alpha(&self) -> u64 {
        self.id
    }
}

impl Engine {
    pub fn beta(&self) -> u64 {
        self.id + 1
    }
}

impl Runner for Engine {
    fn start(&self) {}
}

mod helpers {
    pub fn ping() -> bool {
        true
    }
}

pub fn top_level() -> usize {
    MAX_ITEMS
}
"#;
    let rs_spans = extract_symbols("./src/lib.rs", rs_src).expect("rust symbols");
    let rs_ids: Vec<&str> = rs_spans.iter().map(|s| s.canonical_id.as_str()).collect();
    for expected in [
        "src/lib.rs#use:std::collections::BTreeMap",
        "src/lib.rs#const:MAX_ITEMS",
        "src/lib.rs#static:GLOBAL_FLAG",
        "src/lib.rs#type:ItemMap",
        "src/lib.rs#struct:Engine",
        "src/lib.rs#enum:State",
        "src/lib.rs#trait:Runner",
        "src/lib.rs#fn:Runner::start",
        "src/lib.rs#impl:Engine",
        "src/lib.rs#fn:Engine::alpha",
        "src/lib.rs#impl:Engine_2",
        "src/lib.rs#fn:Engine_2::beta",
        "src/lib.rs#impl:Runner_for_Engine",
        "src/lib.rs#fn:Runner_for_Engine::start",
        "src/lib.rs#mod:helpers",
        "src/lib.rs#fn:helpers::ping",
        "src/lib.rs#fn:top_level",
    ] {
        assert!(
            rs_ids.contains(&expected),
            "missing Rust symbol `{expected}` in {rs_ids:?}"
        );
    }
    let top_span = rs_spans
        .iter()
        .find(|s| s.canonical_id == "src/lib.rs#fn:top_level")
        .expect("top_level span");
    assert_eq!(
        &rs_src[top_span.start_byte..top_span.end_byte],
        b"pub fn top_level() -> usize {\n    MAX_ITEMS\n}"
    );
    assert!(top_span.start_line >= 1 && top_span.end_line >= top_span.start_line);

    // 2. Python
    let py_src = br#"import os
from pathlib import Path

DEFAULT_TIMEOUT = 30

@cached
def compute(x):
    return x * 2

class Worker:
    def run(self):
        return DEFAULT_TIMEOUT
"#;
    let py_spans = extract_symbols("pkg/worker.py", py_src).expect("python symbols");
    let py_ids: Vec<&str> = py_spans.iter().map(|s| s.canonical_id.as_str()).collect();
    for expected in [
        "pkg/worker.py#import:os",
        "pkg/worker.py#import:pathlib.Path",
        "pkg/worker.py#var:DEFAULT_TIMEOUT",
        "pkg/worker.py#def:compute",
        "pkg/worker.py#class:Worker",
        "pkg/worker.py#def:Worker.run",
    ] {
        assert!(
            py_ids.contains(&expected),
            "missing Python symbol `{expected}` in {py_ids:?}"
        );
    }

    // 3. TypeScript / TSX
    let ts_src = br#"import { Clock } from "./clock";

export interface Options {
    retries: number;
}

export type WorkerId = string;

export enum Mode {
    Fast,
    Safe,
}

export const VERSION = "2.0";
let counter = 0;
var legacy = true;

export function greet(name: string): string {
    return name;
}

export class Client {
    send(): boolean {
        return true;
    }
}
"#;
    let ts_spans = extract_symbols("web/client.ts", ts_src).expect("ts symbols");
    let ts_ids: Vec<&str> = ts_spans.iter().map(|s| s.canonical_id.as_str()).collect();
    for expected in [
        "web/client.ts#import:./clock",
        "web/client.ts#interface:Options",
        "web/client.ts#type:WorkerId",
        "web/client.ts#enum:Mode",
        "web/client.ts#const:VERSION",
        "web/client.ts#let:counter",
        "web/client.ts#var:legacy",
        "web/client.ts#function:greet",
        "web/client.ts#class:Client",
        "web/client.ts#method:Client.send",
    ] {
        assert!(
            ts_ids.contains(&expected),
            "missing TS symbol `{expected}` in {ts_ids:?}"
        );
    }

    // 4. Go
    let go_src = br#"package server

import (
	"fmt"
	"net/http"
)

const DefaultPort = 8080
var BuildTag = "dev"

type Server struct {
	Addr string
}

func NewServer(addr string) *Server {
	return &Server{Addr: addr}
}

func (s *Server) Handle(w http.ResponseWriter, r *http.Request) {
	fmt.Fprintln(w, s.Addr)
}
"#;
    let go_spans = extract_symbols("pkg/server.go", go_src).expect("go symbols");
    let go_ids: Vec<&str> = go_spans.iter().map(|s| s.canonical_id.as_str()).collect();
    for expected in [
        "pkg/server.go#import:fmt",
        "pkg/server.go#import:net/http",
        "pkg/server.go#const:DefaultPort",
        "pkg/server.go#var:BuildTag",
        "pkg/server.go#type:Server",
        "pkg/server.go#func:NewServer",
        "pkg/server.go#method:Server.Handle",
    ] {
        assert!(
            go_ids.contains(&expected),
            "missing Go symbol `{expected}` in {go_ids:?}"
        );
    }

    // 5. JSON
    let json_src = br#"{
  "name": "arks",
  "version": "1.3.0",
  "features": {
    "kinetic": true
  }
}
"#;
    let json_spans: Vec<SymbolSpan> =
        extract_symbols("config/manifest.json", json_src).expect("json symbols");
    let json_ids: Vec<&str> = json_spans.iter().map(|s| s.canonical_id.as_str()).collect();
    assert_eq!(
        json_ids,
        vec![
            "config/manifest.json#key:name",
            "config/manifest.json#key:version",
            "config/manifest.json#key:features",
        ]
    );

    // Fail closed on syntax error, invalid UTF-8, and unsupported extension.
    assert!(extract_symbols("src/bad.rs", b"fn broken( {").is_err());
    assert!(extract_symbols("src/bin.rs", &[0xFF, 0xFE, 0x00]).is_err());
    assert!(extract_symbols("README.md", b"# Hello\n").is_err());
}

#[test]
fn disjoint_eof_sibling_additions_auto_merge_all_five_languages() {
    // 1. Rust: disjoint sibling functions added at exact same EOF insertion point.
    let rs_base = b"pub fn alpha() -> i32 {\n    1\n}\n";
    let rs_ours = b"pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n";
    let rs_theirs = b"pub fn alpha() -> i32 {\n    1\n}\n\npub fn gamma() -> i32 {\n    3\n}\n";
    // Confirm line-level 3-way merge WOULD conflict at EOF.
    assert!(merge_text_three_way(rs_base, rs_ours, rs_theirs).has_conflicts);
    let rs_merged = merge_ast_semantic(
        "src/lib.rs",
        &[Some(rs_ours), Some(rs_theirs)],
        &[Some(rs_base)],
    )
    .expect("rust EOF sibling additions must merge");
    assert_parses_cleanly("src/lib.rs", &rs_merged);
    let rs_text = String::from_utf8(rs_merged).expect("utf8");
    assert!(rs_text.contains("pub fn alpha()"));
    assert!(rs_text.contains("pub fn beta()"));
    assert!(rs_text.contains("pub fn gamma()"));

    // 2. Python: disjoint functions at exact same EOF insertion point.
    let py_base = b"def alpha():\n    return 1\n";
    let py_ours = b"def alpha():\n    return 1\n\ndef beta():\n    return 2\n";
    let py_theirs = b"def alpha():\n    return 1\n\ndef gamma():\n    return 3\n";
    assert!(merge_text_three_way(py_base, py_ours, py_theirs).has_conflicts);
    let py_merged = merge_ast_semantic(
        "app.py",
        &[Some(py_ours), Some(py_theirs)],
        &[Some(py_base)],
    )
    .expect("python EOF sibling additions must merge");
    assert_parses_cleanly("app.py", &py_merged);
    let py_text = String::from_utf8(py_merged).expect("utf8");
    assert!(py_text.contains("def alpha():"));
    assert!(py_text.contains("def beta():"));
    assert!(py_text.contains("def gamma():"));

    // 3. TypeScript: disjoint exported functions at exact same EOF insertion point.
    let ts_base = b"export function alpha(): number {\n  return 1;\n}\n";
    let ts_ours = b"export function alpha(): number {\n  return 1;\n}\n\nexport function beta(): number {\n  return 2;\n}\n";
    let ts_theirs = b"export function alpha(): number {\n  return 1;\n}\n\nexport function gamma(): number {\n  return 3;\n}\n";
    assert!(merge_text_three_way(ts_base, ts_ours, ts_theirs).has_conflicts);
    let ts_merged = merge_ast_semantic(
        "src/index.ts",
        &[Some(ts_ours), Some(ts_theirs)],
        &[Some(ts_base)],
    )
    .expect("ts EOF sibling additions must merge");
    assert_parses_cleanly("src/index.ts", &ts_merged);
    let ts_text = String::from_utf8(ts_merged).expect("utf8");
    assert!(ts_text.contains("export function alpha()"));
    assert!(ts_text.contains("export function beta()"));
    assert!(ts_text.contains("export function gamma()"));

    // 4. Go: disjoint functions at exact same EOF insertion point.
    let go_base = b"package calc\n\nfunc Alpha() int {\n\treturn 1\n}\n";
    let go_ours =
        b"package calc\n\nfunc Alpha() int {\n\treturn 1\n}\n\nfunc Beta() int {\n\treturn 2\n}\n";
    let go_theirs =
        b"package calc\n\nfunc Alpha() int {\n\treturn 1\n}\n\nfunc Gamma() int {\n\treturn 3\n}\n";
    assert!(merge_text_three_way(go_base, go_ours, go_theirs).has_conflicts);
    let go_merged = merge_ast_semantic(
        "calc.go",
        &[Some(go_ours), Some(go_theirs)],
        &[Some(go_base)],
    )
    .expect("go EOF sibling additions must merge");
    assert_parses_cleanly("calc.go", &go_merged);
    let go_text = String::from_utf8(go_merged).expect("utf8");
    assert!(go_text.contains("func Alpha()"));
    assert!(go_text.contains("func Beta()"));
    assert!(go_text.contains("func Gamma()"));

    // 5. JSON: disjoint keys added at end of object.
    let json_base = b"{\n  \"alpha\": 1\n}\n";
    let json_ours = b"{\n  \"alpha\": 1,\n  \"beta\": 2\n}\n";
    let json_theirs = b"{\n  \"alpha\": 1,\n  \"gamma\": 3\n}\n";
    assert!(merge_text_three_way(json_base, json_ours, json_theirs).has_conflicts);
    let json_merged = merge_ast_semantic(
        "settings.json",
        &[Some(json_ours), Some(json_theirs)],
        &[Some(json_base)],
    )
    .expect("json EOF key additions must merge");
    assert_parses_cleanly("settings.json", &json_merged);
    let parsed: serde_json::Value = serde_json::from_slice(&json_merged).expect("valid json");
    assert_eq!(parsed["alpha"], 1);
    assert_eq!(parsed["beta"], 2);
    assert_eq!(parsed["gamma"], 3);
}

#[test]
fn disjoint_edits_imports_attributes_decorators_and_reorders_merge_cleanly() {
    // Rust: disjoint imports, #[derive(...)] preservation, and disjoint struct/fn edits.
    let rs_base = br#"use std::fmt;

/// Core config.
#[derive(Debug)]
pub struct Config {
    pub host: String,
}

#[derive(Debug)]
pub struct Metrics {
    pub hits: u64,
}

pub fn alpha() -> i32 {
    1
}

pub fn beta() -> i32 {
    2
}
"#;
    let rs_ours = br#"use std::fmt;
use std::io;

/// Core config.
#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
}

#[derive(Debug)]
pub struct Metrics {
    pub hits: u64,
}

pub fn alpha() -> i32 {
    10
}

pub fn beta() -> i32 {
    2
}
"#;
    let rs_theirs = br#"use std::fmt;
use std::path::PathBuf;

/// Core config.
#[derive(Debug)]
pub struct Config {
    pub host: String,
}

#[derive(Debug, Default)]
pub struct Metrics {
    pub hits: u64,
    pub misses: u64,
}

pub fn alpha() -> i32 {
    1
}

pub fn beta() -> i32 {
    20
}
"#;
    let rs_merged = merge_ast_semantic(
        "src/cfg.rs",
        &[Some(rs_ours), Some(rs_theirs)],
        &[Some(rs_base)],
    )
    .expect("rust imports + attributes + disjoint structs/fns merge");
    assert_parses_cleanly("src/cfg.rs", &rs_merged);
    let rs_text = String::from_utf8(rs_merged).expect("utf8");
    assert!(rs_text.contains("use std::io;"));
    assert!(rs_text.contains("use std::path::PathBuf;"));
    assert!(rs_text.contains("/// Core config.\n#[derive(Debug, Clone)]\npub struct Config"));
    assert!(rs_text.contains("#[derive(Debug, Default)]\npub struct Metrics"));
    assert!(rs_text.contains("pub port: u16,"));
    assert!(rs_text.contains("pub misses: u64,"));
    assert!(rs_text.contains("10"));
    assert!(rs_text.contains("20"));

    // Python: disjoint imports + @decorator preservation + disjoint class/def edits.
    let py_base = br#"import os

@cached
def alpha():
    return 1

class Service:
    def status(self):
        return "ok"
"#;
    let py_ours = br#"import os
import sys

@cached
def alpha():
    return 11

class Service:
    def status(self):
        return "ok"
"#;
    let py_theirs = br#"import os
import json

@cached
def alpha():
    return 1

class Service:
    def status(self):
        return "healthy"

@logged
def gamma():
    return 3
"#;
    let py_merged = merge_ast_semantic(
        "svc.py",
        &[Some(py_ours), Some(py_theirs)],
        &[Some(py_base)],
    )
    .expect("python imports + decorators + disjoint edits merge");
    assert_parses_cleanly("svc.py", &py_merged);
    let py_text = String::from_utf8(py_merged).expect("utf8");
    assert!(py_text.contains("import sys"));
    assert!(py_text.contains("import json"));
    assert!(py_text.contains("@cached\ndef alpha():\n    return 11"));
    assert!(py_text.contains("return \"healthy\""));
    assert!(py_text.contains("@logged\ndef gamma():"));

    // Go: grouped import block + disjoint method edits.
    let go_base = br#"package api

import (
	"fmt"
)

type Server struct{}

func (s *Server) Health() string {
	return "ok"
}

func (s *Server) Version() string {
	return "1"
}
"#;
    let go_ours = br#"package api

import (
	"fmt"
	"os"
)

type Server struct{}

func (s *Server) Health() string {
	return "healthy"
}

func (s *Server) Version() string {
	return "1"
}
"#;
    let go_theirs = br#"package api

import (
	"fmt"
	"strings"
)

type Server struct{}

func (s *Server) Health() string {
	return "ok"
}

func (s *Server) Version() string {
	return "2"
}
"#;
    let go_merged = merge_ast_semantic(
        "api.go",
        &[Some(go_ours), Some(go_theirs)],
        &[Some(go_base)],
    )
    .expect("go grouped imports + disjoint methods merge");
    assert_parses_cleanly("api.go", &go_merged);
    let go_text = String::from_utf8(go_merged).expect("utf8");
    assert!(go_text.contains("\"fmt\""));
    assert!(go_text.contains("\"os\""));
    assert!(go_text.contains("\"strings\""));
    assert!(go_text.contains("return \"healthy\""));
    assert!(go_text.contains("return \"2\""));

    // TypeScript: disjoint imports + disjoint edits to two different classes/functions.
    let ts_base = br#"import { A } from "./a";

export class Store {
  get(): number {
    return 1;
  }
}

export class Cache {
  size(): number {
    return 0;
  }
}
"#;
    let ts_ours = br#"import { A } from "./a";
import { B } from "./b";

export class Store {
  get(): number {
    return 1;
  }

  put(): boolean {
    return true;
  }
}

export class Cache {
  size(): number {
    return 0;
  }
}
"#;
    let ts_theirs = br#"import { A } from "./a";
import { C } from "./c";

export class Store {
  get(): number {
    return 1;
  }
}

export class Cache {
  size(): number {
    return 42;
  }
}
"#;
    let ts_merged = merge_ast_semantic(
        "store.ts",
        &[Some(ts_ours), Some(ts_theirs)],
        &[Some(ts_base)],
    )
    .expect("ts disjoint classes + imports merge");
    assert_parses_cleanly("store.ts", &ts_merged);
    let ts_text = String::from_utf8(ts_merged).expect("utf8");
    assert!(ts_text.contains("from \"./b\""));
    assert!(ts_text.contains("from \"./c\""));
    assert!(ts_text.contains("put(): boolean"));
    assert!(ts_text.contains("return 42;"));

    // Single-sided reorder + disjoint edit on other side merges cleanly.
    let ro_base = b"pub fn first() -> i32 { 1 }\n\npub fn second() -> i32 { 2 }\n";
    let ro_ours = b"pub fn second() -> i32 { 2 }\n\npub fn first() -> i32 { 1 }\n";
    let ro_theirs = b"pub fn first() -> i32 { 10 }\n\npub fn second() -> i32 { 2 }\n";
    let ro_merged = merge_ast_semantic(
        "src/order.rs",
        &[Some(ro_ours), Some(ro_theirs)],
        &[Some(ro_base)],
    )
    .expect("single-sided reorder + disjoint edit");
    assert_parses_cleanly("src/order.rs", &ro_merged);
    let ro_s = String::from_utf8(ro_merged).expect("utf8");
    assert!(ro_s.find("second").expect("second") < ro_s.find("first").expect("first"));
    assert!(ro_s.contains("10"));
}

#[test]
fn overlapping_edits_delete_modify_and_malformed_syntax_fail_closed_to_g57() {
    // 1. Overlapping edit to the SAME function body -> None.
    let base = b"pub fn compute(x: i32) -> i32 {\n    x + 1\n}\n";
    let ours = b"pub fn compute(x: i32) -> i32 {\n    x + 10\n}\n";
    let theirs = b"pub fn compute(x: i32) -> i32 {\n    x + 20\n}\n";
    assert!(
        merge_ast_semantic("src/calc.rs", &[Some(ours), Some(theirs)], &[Some(base)]).is_none()
    );

    // Verify full `merge_trees_algebraic` falls back cleanly to G57 ConflictManifest with 0 .jjconflict-* trees!
    let mut store = MemoryObjectStore::default();
    let t_base = put_tree(&mut store, &[("src/calc.rs", base)]);
    let t_ours = put_tree(&mut store, &[("src/calc.rs", ours)]);
    let t_theirs = put_tree(&mut store, &[("src/calc.rs", theirs)]);
    let expr = ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs));
    let outcome = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &expr,
        SameChangePolicy::Accept,
        &ResolverRegistry::with_ast_merge(),
    )
    .expect("merge_trees_algebraic");
    let manifest = outcome
        .conflict_manifest
        .expect("overlapping function edit must fall back to G57 conflict manifest");
    assert_eq!(manifest.paths.len(), 1);
    assert_eq!(manifest.paths[0].path, "src/calc.rs");
    assert!(outcome.resolver_merged_paths.is_empty());

    let mut tree_paths = Vec::new();
    collect_tree_paths(&store, &outcome.git_tree_oid, "", &mut tree_paths);
    assert!(
        tree_paths.iter().all(|p| !p.contains(".jjconflict")),
        "zero .jjconflict-* trees permitted: {tree_paths:?}"
    );

    // 2. Delete vs modify on same symbol -> None.
    let del_base = b"pub fn a() -> i32 { 1 }\n\npub fn b() -> i32 { 2 }\n";
    let del_ours = b"pub fn a() -> i32 { 1 }\n";
    let mod_theirs = b"pub fn a() -> i32 { 1 }\n\npub fn b() -> i32 { 22 }\n";
    assert!(
        merge_ast_semantic(
            "src/dm.rs",
            &[Some(del_ours), Some(mod_theirs)],
            &[Some(del_base)]
        )
        .is_none()
    );

    // 3. Malformed syntax on either side -> None AND G57 fallback in merge_trees_algebraic!
    let bad_ours = b"pub fn compute(x: i32) -> i32 {\n    x + 10\n"; // missing closing brace
    let bad_theirs = b"pub fn compute(x: i32) -> i32 {\n    x + 20\n}\n";
    assert!(
        merge_ast_semantic(
            "src/bad.rs",
            &[Some(bad_ours), Some(bad_theirs)],
            &[Some(base)]
        )
        .is_none()
    );
    let t_bad_ours = put_tree(&mut store, &[("src/bad.rs", bad_ours)]);
    let t_bad_theirs = put_tree(&mut store, &[("src/bad.rs", bad_theirs)]);
    let t_bad_base = put_tree(&mut store, &[("src/bad.rs", base)]);
    let bad_expr = ConflictExpr::three_way(Some(t_bad_base), Some(t_bad_ours), Some(t_bad_theirs));
    let bad_outcome = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &bad_expr,
        SameChangePolicy::Accept,
        &ResolverRegistry::with_ast_merge(),
    )
    .expect("malformed fallback");
    assert!(
        bad_outcome.conflict_manifest.is_some(),
        "malformed overlapping edit must fall back to G57 ConflictManifest"
    );
    assert!(bad_outcome.resolver_merged_paths.is_empty());

    // 4. Duplicate JSON keys fail closed.
    let dup_json = b"{\"a\": 1, \"a\": 2}\n";
    let ok_json = b"{\"a\": 1, \"b\": 3}\n";
    assert!(
        merge_ast_semantic(
            "dup.json",
            &[Some(dup_json), Some(ok_json)],
            &[Some(b"{\"a\": 1}")]
        )
        .is_none()
    );

    // 5. Ambiguous duplicate impl blocks modified differently on both sides fail closed.
    let dup_base = b"struct S;\n\nimpl S { fn a(&self) {} }\n\nimpl S { fn b(&self) {} }\n";
    let dup_ours =
        b"struct S;\n\nimpl S { fn a(&self) { let _ = 1; } }\n\nimpl S { fn b(&self) {} }\n";
    let dup_theirs =
        b"struct S;\n\nimpl S { fn a(&self) {} }\n\nimpl S { fn b(&self) { let _ = 2; } }\n";
    assert!(
        merge_ast_semantic(
            "src/dup.rs",
            &[Some(dup_ours), Some(dup_theirs)],
            &[Some(dup_base)]
        )
        .is_none()
    );

    // 6. Non-UTF-8 and unsupported extension fail closed.
    assert!(
        merge_ast_semantic(
            "src/bin.rs",
            &[Some(&[0xFF, 0xFE]), Some(base)],
            &[Some(base)]
        )
        .is_none()
    );
    assert!(
        merge_ast_semantic("README.md", &[Some(b"a\n"), Some(b"b\n")], &[Some(b"c\n")]).is_none()
    );
}

#[test]
fn merge_trees_algebraic_with_ast_merge_and_toml_config_end_to_end() {
    let mut store = MemoryObjectStore::default();
    let rs_base = b"pub fn alpha() -> i32 {\n    1\n}\n";
    let rs_ours = b"pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n";
    let rs_theirs = b"pub fn alpha() -> i32 {\n    1\n}\n\npub fn gamma() -> i32 {\n    3\n}\n";

    let py_base = b"def one():\n    return 1\n";
    let py_ours = b"def one():\n    return 1\n\ndef two():\n    return 2\n";
    let py_theirs = b"def one():\n    return 1\n\ndef three():\n    return 3\n";

    let t_base = put_tree(
        &mut store,
        &[("src/lib.rs", rs_base), ("scripts/run.py", py_base)],
    );
    let t_ours = put_tree(
        &mut store,
        &[("src/lib.rs", rs_ours), ("scripts/run.py", py_ours)],
    );
    let t_theirs = put_tree(
        &mut store,
        &[("src/lib.rs", rs_theirs), ("scripts/run.py", py_theirs)],
    );

    let expr = ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs));
    let outcome = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &expr,
        SameChangePolicy::Accept,
        &ResolverRegistry::with_ast_merge(),
    )
    .expect("merge trees with ast-merge");

    assert!(
        outcome.conflict_manifest.is_none(),
        "expected clean AST K-Merge, got conflicts: {:?}",
        outcome.conflict_manifest
    );
    assert_eq!(
        outcome.resolver_merged_paths,
        vec!["scripts/run.py".to_string(), "src/lib.rs".to_string()]
    );

    let merged_rs = read_tree_blob(&store, &outcome.git_tree_oid, "src/lib.rs");
    let merged_py = read_tree_blob(&store, &outcome.git_tree_oid, "scripts/run.py");
    assert_parses_cleanly("src/lib.rs", &merged_rs);
    assert_parses_cleanly("scripts/run.py", &merged_py);
    let rs_s = String::from_utf8(merged_rs).expect("utf8");
    let py_s = String::from_utf8(merged_py).expect("utf8");
    assert!(rs_s.contains("beta") && rs_s.contains("gamma"));
    assert!(py_s.contains("two") && py_s.contains("three"));

    // Verify `.arks/resolvers.toml` parsing for `"*.rs" = "ast-merge"`.
    let toml_reg = ResolverRegistry::parse_toml("[resolvers]\n\"*.rs\" = \"ast-merge\"\n")
        .expect("parse resolvers.toml");
    assert_eq!(
        toml_reg.match_path("src/lib.rs"),
        Some(ResolverKind::AstMerge)
    );
    assert_eq!(toml_reg.match_path("scripts/run.py"), None);
    let toml_merged = toml_reg
        .try_resolve(
            "src/lib.rs",
            &[Some(rs_ours), Some(rs_theirs)],
            &[Some(rs_base)],
        )
        .expect("resolve")
        .expect("toml ast-merge");
    assert_parses_cleanly("src/lib.rs", &toml_merged);
}

#[test]
fn n_way_iterative_merge_crlf_preservation_and_byte_determinism() {
    // N-way (4-way: 3 positive sides, 2 bases) iterative fold with CRLF preservation.
    let base1 = b"pub fn a() -> i32 {\r\n    1\r\n}\r\n";
    let side1 = b"pub fn a() -> i32 {\r\n    1\r\n}\r\n\r\npub fn b() -> i32 {\r\n    2\r\n}\r\n";
    let side2 = b"pub fn a() -> i32 {\r\n    1\r\n}\r\n\r\npub fn c() -> i32 {\r\n    3\r\n}\r\n";
    let side3 = b"pub fn a() -> i32 {\r\n    1\r\n}\r\n\r\npub fn d() -> i32 {\r\n    4\r\n}\r\n";

    let first = merge_ast_semantic(
        "src/nway.rs",
        &[Some(side1), Some(side2), Some(side3)],
        &[Some(base1), Some(base1)],
    )
    .expect("n-way merge");
    assert_parses_cleanly("src/nway.rs", &first);
    assert!(first.windows(2).any(|w| w == b"\r\n"), "CRLF preserved");
    let text = String::from_utf8(first.clone()).expect("utf8");
    assert!(
        text.contains("fn a()")
            && text.contains("fn b()")
            && text.contains("fn c()")
            && text.contains("fn d()")
    );

    // Byte-for-byte determinism across 25 repeated executions.
    for _ in 0..25 {
        let again = merge_ast_semantic(
            "src/nway.rs",
            &[Some(side1), Some(side2), Some(side3)],
            &[Some(base1), Some(base1)],
        )
        .expect("deterministic repeat");
        assert_eq!(first, again, "AST K-Merge must be 100% byte-deterministic");
    }

    // Identical modification on both sides collapses cleanly.
    let same_edit = b"pub fn a() -> i32 {\r\n    99\r\n}\r\n";
    let collapsed = merge_ast_semantic(
        "src/same.rs",
        &[Some(same_edit), Some(same_edit)],
        &[Some(base1)],
    )
    .expect("identical edits collapse");
    assert_eq!(collapsed, same_edit);

    // Clean deletion on one side while unchanged on other side.
    let del_base = b"pub fn keep() -> i32 { 1 }\n\npub fn drop_me() -> i32 { 2 }\n";
    let del_ours = b"pub fn keep() -> i32 { 1 }\n";
    let del_theirs = b"pub fn keep() -> i32 { 10 }\n\npub fn drop_me() -> i32 { 2 }\n";
    let del_merged = merge_ast_semantic(
        "src/del.rs",
        &[Some(del_ours), Some(del_theirs)],
        &[Some(del_base)],
    )
    .expect("clean deletion + disjoint edit");
    assert_parses_cleanly("src/del.rs", &del_merged);
    let del_s = String::from_utf8(del_merged).expect("utf8");
    assert!(del_s.contains("10"));
    assert!(!del_s.contains("drop_me"));
}

#[test]
fn wave5b_adversarial_fail_closed_and_span_regressions() {
    // 1. Overlapping Rust `use std::collections::{...}` and delete-vs-modify MUST fail closed,
    //    while disjoint imports of different modules still merge cleanly.
    let use_base = b"use std::collections::{HashMap};\n\npub fn a() -> i32 { 1 }\n";
    let use_ours = b"use std::collections::{HashMap, HashSet};\n\npub fn a() -> i32 { 1 }\n";
    let use_theirs = b"use std::collections::{HashMap, BTreeMap};\n\npub fn a() -> i32 { 1 }\n";
    assert!(
        merge_ast_semantic(
            "src/imports.rs",
            &[Some(use_ours), Some(use_theirs)],
            &[Some(use_base)]
        )
        .is_none(),
        "concurrent edits to same module use-list must fail closed"
    );
    let use_del = b"pub fn a() -> i32 { 1 }\n";
    assert!(
        merge_ast_semantic(
            "src/imports.rs",
            &[Some(use_del), Some(use_theirs)],
            &[Some(use_base)]
        )
        .is_none(),
        "delete-vs-modify on use-list must fail closed"
    );
    let use_disjoint_theirs =
        b"use std::collections::{HashMap};\nuse std::path::PathBuf;\n\npub fn a() -> i32 { 1 }\n";
    let use_merged = merge_ast_semantic(
        "src/imports.rs",
        &[Some(use_ours), Some(use_disjoint_theirs)],
        &[Some(use_base)],
    )
    .expect("disjoint module imports must still merge cleanly");
    assert_parses_cleanly("src/imports.rs", &use_merged);
    let use_text = String::from_utf8(use_merged).expect("utf8");
    assert!(use_text.contains("HashSet") && use_text.contains("PathBuf"));

    // 2. Anonymous/unkeyed items: Go `const (...)`, Rust `#![allow(...)]`, TS `export default`,
    //    and Python `if __name__` concurrent edits & delete-vs-modify MUST fail closed.
    let go_const_base = b"package p\n\nconst (\n\tA = 1\n\tB = 2\n)\n";
    let go_const_ours = b"package p\n\nconst (\n\tA = 10\n\tB = 2\n)\n";
    let go_const_theirs = b"package p\n\nconst (\n\tA = 1\n\tB = 20\n)\n";
    assert!(
        merge_ast_semantic(
            "consts.go",
            &[Some(go_const_ours), Some(go_const_theirs)],
            &[Some(go_const_base)]
        )
        .is_none()
    );

    let attr_base = b"#![allow(dead_code)]\n\npub fn f() -> i32 { 1 }\n";
    let attr_ours = b"#![allow(dead_code, unused)]\n\npub fn f() -> i32 { 1 }\n";
    let attr_theirs = b"#![allow(dead_code, warnings)]\n\npub fn f() -> i32 { 1 }\n";
    let attr_del = b"pub fn f() -> i32 { 1 }\n";
    assert!(
        merge_ast_semantic(
            "src/attr.rs",
            &[Some(attr_ours), Some(attr_theirs)],
            &[Some(attr_base)]
        )
        .is_none()
    );
    assert!(
        merge_ast_semantic(
            "src/attr.rs",
            &[Some(attr_del), Some(attr_theirs)],
            &[Some(attr_base)]
        )
        .is_none()
    );

    let ts_def_base = b"export default { a: 1 };\n";
    let ts_def_ours = b"export default { a: 2 };\n";
    let ts_def_theirs = b"export default { a: 3 };\n";
    assert!(
        merge_ast_semantic(
            "mod.ts",
            &[Some(ts_def_ours), Some(ts_def_theirs)],
            &[Some(ts_def_base)]
        )
        .is_none()
    );

    let py_main_base = b"if __name__ == \"__main__\":\n    run(1)\n";
    let py_main_ours = b"if __name__ == \"__main__\":\n    run(2)\n";
    let py_main_theirs = b"if __name__ == \"__main__\":\n    run(3)\n";
    assert!(
        merge_ast_semantic(
            "cli.py",
            &[Some(py_main_ours), Some(py_main_theirs)],
            &[Some(py_main_base)]
        )
        .is_none()
    );

    // 3. Same-namespace kind-change collisions: TS `const a` vs `let a` / `var a`
    //    and Rust `struct Foo` vs `enum Foo` / `type Foo` MUST fail closed.
    let ts_kind_base = b"export const a = 1;\n";
    let ts_kind_ours = b"export let a = 1;\n";
    let ts_kind_theirs = b"export var a = 1;\n";
    assert!(
        merge_ast_semantic(
            "vars.ts",
            &[Some(ts_kind_ours), Some(ts_kind_theirs)],
            &[Some(ts_kind_base)]
        )
        .is_none()
    );
    assert!(
        merge_ast_semantic(
            "vars.ts",
            &[Some(b"const a = 1;\n"), Some(b"let a = 2;\n")],
            &[Some(b"")]
        )
        .is_none()
    );
    assert!(
        merge_ast_semantic(
            "types.rs",
            &[
                Some(b"pub struct Foo { pub x: i32 }\n"),
                Some(b"pub enum Foo { A, B }\n")
            ],
            &[Some(b"")]
        )
        .is_none()
    );
    assert!(
        merge_ast_semantic(
            "types.rs",
            &[
                Some(b"pub struct Foo { pub x: i32 }\n"),
                Some(b"pub type Foo = i32;\n")
            ],
            &[Some(b"pub struct Foo;\n")]
        )
        .is_none()
    );

    // 4. JSON add/add (`removes[i] == None`): `{}` vs `[1, 2]` and colliding keys MUST fail closed;
    //    disjoint JSON objects merge cleanly.
    assert!(
        merge_ast_semantic("data.json", &[Some(b"{}\n"), Some(b"[1, 2]\n")], &[None]).is_none(),
        "JSON add/add of object vs array must fail closed"
    );
    assert!(
        merge_ast_semantic("data.json", &[Some(b"[1, 2]\n"), Some(b"{}\n")], &[None]).is_none()
    );
    assert!(
        merge_ast_semantic(
            "data.json",
            &[Some(b"{\"a\": 1}\n"), Some(b"{\"a\": 2}\n")],
            &[None]
        )
        .is_none()
    );
    let json_add_ok = merge_ast_semantic(
        "data.json",
        &[Some(b"{\"a\": 1}\n"), Some(b"{\"b\": 2}\n")],
        &[None],
    )
    .expect("disjoint JSON object add/add merges cleanly");
    let v: serde_json::Value = serde_json::from_slice(&json_add_ok).expect("json");
    assert_eq!(v["a"], 1);
    assert_eq!(v["b"], 2);

    // 5. Detached Rust `#[cfg(test)]` stays attached across intervening comments and blank lines!
    let attr_gap_base =
        b"#[cfg(test)]\n// separated comment\n\nfn test_alpha() {\n    assert_eq!(1, 1);\n}\n";
    let attr_gap_ours =
        b"#[cfg(test)]\n// separated comment\n\nfn test_alpha() {\n    assert_eq!(2, 2);\n}\n";
    let attr_gap_theirs = b"#[cfg(test)]\n// separated comment\n\nfn test_alpha() {\n    assert_eq!(1, 1);\n}\n\nfn helper() -> i32 {\n    7\n}\n";
    let attr_gap_merged = merge_ast_semantic(
        "src/tests.rs",
        &[Some(attr_gap_ours), Some(attr_gap_theirs)],
        &[Some(attr_gap_base)],
    )
    .expect("detached #[cfg(test)] with intervening comment/blank line merges cleanly");
    assert_parses_cleanly("src/tests.rs", &attr_gap_merged);
    let attr_gap_s = String::from_utf8(attr_gap_merged).expect("utf8");
    assert_eq!(
        attr_gap_s.matches("#[cfg(test)]").count(),
        1,
        "attribute must not detach or duplicate: {attr_gap_s}"
    );
    assert!(attr_gap_s.contains("assert_eq!(2, 2);"));
    assert!(attr_gap_s.contains("fn helper()"));

    // 6. Rust `///` and `/** ... */` doc comments are included in extracted symbol spans!
    let doc_src = b"/// Outer doc 1\n/// Outer doc 2\n#[inline]\npub fn documented() -> i32 {\n    42\n}\n\n/** Block doc */\npub fn block_doc() -> i32 {\n    7\n}\n";
    let doc_spans = extract_symbols("src/doc.rs", doc_src).expect("rust doc spans");
    let doc_fn = doc_spans
        .iter()
        .find(|s| s.canonical_id == "src/doc.rs#fn:documented")
        .expect("documented span");
    assert_eq!(doc_fn.start_line, 1);
    assert_eq!(doc_fn.start_byte, 0);
    assert!(
        std::str::from_utf8(&doc_src[doc_fn.start_byte..doc_fn.end_byte])
            .expect("utf8")
            .starts_with("/// Outer doc 1")
    );
    let block_fn = doc_spans
        .iter()
        .find(|s| s.canonical_id == "src/doc.rs#fn:block_doc")
        .expect("block_doc span");
    assert!(
        std::str::from_utf8(&doc_src[block_fn.start_byte..block_fn.end_byte])
            .expect("utf8")
            .starts_with("/** Block doc */")
    );

    // 7. Python `import a as b` preserves delimiter (`a_as_b` instead of `aasb`).
    let py_alias = b"import numpy as np\nfrom pathlib import Path as P\n";
    let py_spans = extract_symbols("pkg/alias.py", py_alias).expect("py alias spans");
    let py_ids: Vec<&str> = py_spans.iter().map(|s| s.canonical_id.as_str()).collect();
    assert!(
        py_ids.contains(&"pkg/alias.py#import:numpy_as_np"),
        "{py_ids:?}"
    );
    assert!(
        py_ids.contains(&"pkg/alias.py#import:pathlib.Path_as_P"),
        "{py_ids:?}"
    );

    // 8. Go grouped import alias collision fails closed (`None`).
    let go_imp_base = b"package p\n\nimport (\n\t\"net/http\"\n)\n";
    let go_imp_ours = b"package p\n\nimport (\n\th1 \"net/http\"\n)\n";
    let go_imp_theirs = b"package p\n\nimport (\n\th2 \"net/http\"\n)\n";
    assert!(
        merge_ast_semantic(
            "imp.go",
            &[Some(go_imp_ours), Some(go_imp_theirs)],
            &[Some(go_imp_base)]
        )
        .is_none()
    );
}
