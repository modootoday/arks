//! Syntax/AST-aware semantic 3-way and N-way `K-Merge` and symbol span extraction
//! powered by `tree-sitter` (MIT core + permissive MIT grammars only).
//!
//! Spec: `.spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md` §7.1 #2–#3.
//!
//! Invariants: deterministic (`BTreeMap`/`BTreeSet` only), fail-closed (`None`) on
//! syntax errors, overlapping symbol edits, delete/modify collisions, ambiguous
//! duplicate keys, or post-merge syntax errors; zero `unsafe`, zero panics/unwraps.

use crate::error::KineticError;
use crate::resolvers::{detect_line_ending, merge_json_value, strip_utf8_bom};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::{Language, Node, Parser, Tree};

/// Supported `tree-sitter` languages for AST symbol extraction and semantic `K-Merge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AstLanguage {
    Rust,
    Python,
    TypeScript,
    Tsx,
    Go,
    Json,
}

impl AstLanguage {
    /// Detect AST language from a repository-relative or file path extension.
    pub fn from_path(path: &str) -> Option<Self> {
        let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let (stem, ext) = base.rsplit_once('.')?;
        if stem.is_empty() {
            return None;
        }
        match ext.to_ascii_lowercase().as_str() {
            "rs" => Some(Self::Rust),
            "py" => Some(Self::Python),
            "ts" | "mts" | "cts" | "js" | "mjs" | "cjs" => Some(Self::TypeScript),
            "tsx" | "jsx" => Some(Self::Tsx),
            "go" => Some(Self::Go),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    /// Return the `tree-sitter` grammar `Language` for this language variant.
    pub fn language(&self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::Json => tree_sitter_json::LANGUAGE.into(),
        }
    }
}

/// Extracted named symbol span for semantic intent graphs and symbol-level leases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolSpan {
    pub path: String,
    pub kind: String,
    pub name: String,
    pub canonical_id: String, // "<path>#<kind>:<name>"
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: u32, // 1-based
    pub end_line: u32,   // 1-based
}

fn three_way_eq<T: PartialEq>(base: T, ours: T, theirs: T) -> Option<T> {
    if ours == base {
        Some(theirs)
    } else if theirs == base || ours == theirs {
        Some(ours)
    } else {
        None
    }
}

fn tree_any(root: Node<'_>, pred: impl Fn(Node<'_>) -> bool) -> bool {
    let mut c = root.walk();
    loop {
        if pred(c.node()) {
            return true;
        }
        if !c.goto_first_child() {
            while !c.goto_next_sibling() {
                if !c.goto_parent() {
                    return false;
                }
            }
        }
    }
}

fn parse_checked(lang: AstLanguage, src: &[u8]) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&lang.language()).ok()?;
    let tree = parser.parse(src, None)?;
    let r = tree.root_node();
    (!r.has_error() && !tree_any(r, |n| n.is_error() || n.is_missing())).then_some(tree)
}

fn kids(n: Node<'_>) -> Vec<Node<'_>> {
    let mut c = n.walk();
    n.named_children(&mut c).collect()
}

fn only_kid<'a>(n: Node<'a>, ks: &[&str]) -> Option<Node<'a>> {
    let mut it = kids(n).into_iter().filter(|c| ks.contains(&c.kind()));
    let first = it.next()?;
    it.next().is_none().then_some(first)
}

fn txt<'a>(n: Node<'_>, s: &'a str) -> Option<&'a str> {
    s.get(n.start_byte()..n.end_byte())
}

fn fld<'a>(n: Node<'_>, f: &str, s: &'a str) -> Option<&'a str> {
    txt(n.child_by_field_name(f)?, s)
}

fn ident_fld<'a>(n: Node<'_>, f: &str, s: &'a str) -> Option<&'a str> {
    n.child_by_field_name(f)
        .filter(|x| x.kind() == "identifier")
        .and_then(|x| txt(x, s))
}

fn fld_all<'a>(n: Node<'_>, f: &str, s: &'a str) -> Vec<&'a str> {
    let mut c = n.walk();
    n.children_by_field_name(f, &mut c)
        .filter_map(|x| txt(x, s))
        .collect()
}

fn compact(s: &str) -> String {
    s.split_whitespace().collect()
}

fn apply_eol(text: String, eol: &str) -> Vec<u8> {
    if eol == "\r\n" {
        text.replace('\n', "\r\n").into_bytes()
    } else {
        text.into_bytes()
    }
}

fn go_import_spec_nodes(root: Node<'_>) -> Vec<Node<'_>> {
    let (mut out, mut stack) = (Vec::new(), vec![root]);
    while let Some(n) = stack.pop() {
        if n.kind() == "import_spec" {
            out.push(n);
            continue;
        }
        for ch in kids(n).into_iter().rev() {
            let k = ch.kind();
            if k == "import_spec" || k == "import_declaration" || k == "import_spec_list" {
                stack.push(ch);
            }
        }
    }
    out
}

struct Spans<'a>(&'a str, &'a str, &'a mut Vec<SymbolSpan>);

impl Spans<'_> {
    fn push(&mut self, kind: &str, name: impl Into<String>, start: usize, end: usize) {
        let name = name.into();
        if name.is_empty() {
            return;
        }
        let nl = |x: &[u8]| x.iter().filter(|&&b| b == b'\n').count() as u32;
        let b = self.1.as_bytes();
        let cs = start.min(b.len());
        let ce = end.min(b.len()).max(cs);
        let sl = nl(&b[..cs]) + 1;
        let sub = &b[cs..ce];
        let eff = if sub.len() > 1 {
            sub.strip_suffix(b"\n").unwrap_or(sub)
        } else {
            sub
        };
        self.2.push(SymbolSpan {
            path: self.0.to_string(),
            kind: kind.to_string(),
            canonical_id: format!("{}#{kind}:{name}", self.0),
            name,
            start_byte: start,
            end_byte: end,
            start_line: sl,
            end_line: sl.saturating_add(nl(eff)),
        });
    }

    fn node(&mut self, kind: &str, name: impl Into<String>, n: Node<'_>) {
        self.push(kind, name, n.start_byte(), n.end_byte());
    }
}

// ---------------------------------------------------------------------------
// Grammar Classification & Symbol Span Extraction
// ---------------------------------------------------------------------------

fn unwrap_ts(n: Node<'_>) -> Option<Node<'_>> {
    if n.kind() != "export_statement" {
        return Some(n);
    }
    n.child_by_field_name("declaration")
        .or_else(|| n.child_by_field_name("value"))
}

fn ts_var_kind(n: Node<'_>, s: &str) -> &'static str {
    match (n.kind(), fld(n, "kind", s)) {
        ("variable_declaration", _) => "var",
        (_, Some("let")) => "let",
        _ => "const",
    }
}

fn go_recv_type(recv: Node<'_>, s: &str) -> Option<String> {
    let p = kids(recv)
        .into_iter()
        .find(|n| n.kind() == "parameter_declaration")?;
    let mut ty = p.child_by_field_name("type")?;
    while let Some(next) = match ty.kind() {
        "pointer_type" => ty.named_child(0),
        "generic_type" => ty.child_by_field_name("type"),
        _ => None,
    } {
        ty = next;
    }
    txt(ty, s).map(compact)
}

fn decl_identity(lang: AstLanguage, n: Node<'_>, s: &str) -> Option<(&'static str, String)> {
    match lang {
        AstLanguage::Rust => match n.kind() {
            "impl_item" => {
                let ty = compact(fld(n, "type", s)?);
                let id =
                    fld(n, "trait", s).map_or(ty.clone(), |t| format!("{}_for_{ty}", compact(t)));
                Some(("impl", id))
            }
            "function_item" | "function_signature_item" => Some(("fn", fld(n, "name", s)?.into())),
            "struct_item" => Some(("struct", fld(n, "name", s)?.into())),
            "enum_item" => Some(("enum", fld(n, "name", s)?.into())),
            "trait_item" => Some(("trait", fld(n, "name", s)?.into())),
            "mod_item" => Some(("mod", fld(n, "name", s)?.into())),
            "const_item" => Some(("const", fld(n, "name", s)?.into())),
            "static_item" => Some(("static", fld(n, "name", s)?.into())),
            "type_item" => Some(("type", fld(n, "name", s)?.into())),
            "macro_definition" => Some(("macro", fld(n, "name", s)?.into())),
            _ => None,
        },
        AstLanguage::Python => {
            let inner = if n.kind() == "decorated_definition" {
                n.child_by_field_name("definition")?
            } else {
                n
            };
            match inner.kind() {
                "function_definition" => Some(("def", fld(inner, "name", s)?.into())),
                "class_definition" => Some(("class", fld(inner, "name", s)?.into())),
                "expression_statement" => {
                    let a = inner.named_child(0).filter(|x| x.kind() == "assignment")?;
                    Some(("var", ident_fld(a, "left", s)?.into()))
                }
                _ => None,
            }
        }
        AstLanguage::TypeScript | AstLanguage::Tsx => {
            let inner = unwrap_ts(n)?;
            match inner.kind() {
                "function_declaration" | "generator_function_declaration" => {
                    Some(("function", fld(inner, "name", s)?.into()))
                }
                "class_declaration" | "abstract_class_declaration" => {
                    Some(("class", fld(inner, "name", s)?.into()))
                }
                "interface_declaration" => Some(("interface", fld(inner, "name", s)?.into())),
                "type_alias_declaration" => Some(("type", fld(inner, "name", s)?.into())),
                "enum_declaration" => Some(("enum", fld(inner, "name", s)?.into())),
                "lexical_declaration" | "variable_declaration" => {
                    let d = only_kid(inner, &["variable_declarator"])?;
                    Some((ts_var_kind(inner, s), ident_fld(d, "name", s)?.into()))
                }
                _ => None,
            }
        }
        AstLanguage::Go => match n.kind() {
            "function_declaration" => Some(("func", fld(n, "name", s)?.into())),
            "method_declaration" => {
                let rt = go_recv_type(n.child_by_field_name("receiver")?, s)?;
                Some(("method", format!("{rt}.{}", fld(n, "name", s)?)))
            }
            "type_declaration" => {
                let sp = only_kid(n, &["type_spec", "type_alias"])?;
                Some(("type", fld(sp, "name", s)?.into()))
            }
            "const_declaration" => {
                let ns = fld_all(only_kid(n, &["const_spec"])?, "name", s);
                (ns.len() == 1).then(|| ("const", ns[0].into()))
            }
            "var_declaration" => {
                let ns = fld_all(only_kid(n, &["var_spec"])?, "name", s);
                (ns.len() == 1).then(|| ("var", ns[0].into()))
            }
            _ => None,
        },
        AstLanguage::Json => None,
    }
}

/// Extract deterministic top-level and member-level named symbol spans across
/// Rust, Python, TypeScript/TSX/JS, Go, and JSON.
pub fn extract_symbols(path: &str, source: &[u8]) -> Result<Vec<SymbolSpan>, KineticError> {
    let mut norm = path.replace('\\', "/");
    while let Some(r) = norm.strip_prefix("./").or_else(|| norm.strip_prefix('/')) {
        norm = r.to_string();
    }
    let lang = AstLanguage::from_path(&norm).ok_or_else(|| {
        KineticError::InvalidFormat(format!("unsupported AST language for path `{norm}`"))
    })?;
    let src = std::str::from_utf8(source).map_err(|err| {
        KineticError::InvalidFormat(format!("invalid UTF-8 source for `{norm}`: {err}"))
    })?;
    let tree = parse_checked(lang, source).ok_or_else(|| {
        KineticError::InvalidFormat(format!("syntax error while parsing `{norm}`"))
    })?;
    let mut out = Vec::new();
    let mut sp = Spans(&norm, src, &mut out);
    let root = tree.root_node();
    match lang {
        AstLanguage::Rust => extract_rust(root, None, &mut BTreeMap::new(), &mut sp),
        AstLanguage::Python => extract_python(root, None, &mut sp),
        AstLanguage::TypeScript | AstLanguage::Tsx => extract_ts(root, &mut sp),
        AstLanguage::Go => extract_go(root, &mut sp),
        AstLanguage::Json => {
            if let Some(obj) = kids(root).into_iter().find(|n| n.kind() == "object") {
                for p in kids(obj).into_iter().filter(|n| n.kind() == "pair") {
                    if let Some(raw) = fld(p, "key", sp.1) {
                        let k = serde_json::from_str::<String>(raw)
                            .unwrap_or_else(|_| raw.trim_matches('"').to_string());
                        sp.node("key", k, p);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn is_rust_outer_doc(n: Node<'_>, src: &str) -> bool {
    let Some(t) = txt(n, src).map(str::trim_start) else {
        return false;
    };
    match n.kind() {
        "line_comment" => match t.strip_prefix("///") {
            Some(rest) => !rest.starts_with('/'),
            None => false,
        },
        "block_comment" => {
            if t == "/**/" {
                return false;
            }
            match t.strip_prefix("/**") {
                Some(rest) => !rest.starts_with('*'),
                None => false,
            }
        }
        _ => false,
    }
}

fn compact_py_import_spec(s: &str) -> String {
    s.split(',')
        .map(|part| part.split_whitespace().collect::<Vec<_>>().join("_"))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

fn extract_rust(
    n: Node<'_>,
    pfx: Option<&str>,
    impls: &mut BTreeMap<String, usize>,
    sp: &mut Spans<'_>,
) {
    let mut leading_start: Option<usize> = None;
    let mut leading_has_attr = false;
    let mut leading_end_row: usize = 0;
    let mut prev_item_end_row: Option<usize> = None;

    for ch in kids(n) {
        if ch.kind() == "attribute_item" {
            if leading_start.is_some()
                && !leading_has_attr
                && ch.start_position().row > leading_end_row.saturating_add(1)
            {
                leading_start = Some(ch.start_byte());
            } else {
                leading_start = leading_start.or(Some(ch.start_byte()));
            }
            leading_has_attr = true;
            leading_end_row = ch.end_position().row;
            continue;
        }
        if is_rust_outer_doc(ch, sp.1) {
            if prev_item_end_row == Some(ch.start_position().row) {
                continue;
            }
            if leading_start.is_some()
                && !leading_has_attr
                && ch.start_position().row > leading_end_row.saturating_add(1)
            {
                leading_start = Some(ch.start_byte());
            } else {
                leading_start = leading_start.or(Some(ch.start_byte()));
            }
            leading_end_row = ch.end_position().row;
            continue;
        }
        if matches!(ch.kind(), "line_comment" | "block_comment") {
            if !leading_has_attr {
                leading_start = None;
            }
            continue;
        }
        let s = match leading_start.take() {
            Some(ls)
                if leading_has_attr
                    || ch.start_position().row <= leading_end_row.saturating_add(1) =>
            {
                ls
            }
            _ => ch.start_byte(),
        };
        leading_has_attr = false;
        let e = ch.end_byte();
        prev_item_end_row = Some(ch.end_position().row);

        if ch.kind() == "use_declaration" {
            if let Some(arg) = fld(ch, "argument", sp.1) {
                sp.push("use", compact(arg), s, e);
            }
        } else if let Some((k, raw)) = decl_identity(AstLanguage::Rust, ch, sp.1) {
            let mut name = pfx.map_or(raw.clone(), |p| format!("{p}::{raw}"));
            if k == "impl" {
                let c = impls.entry(name.clone()).or_insert(0);
                *c += 1;
                if *c > 1 {
                    name = format!("{name}_{c}");
                }
            }
            sp.push(k, name.clone(), s, e);
            if matches!(ch.kind(), "impl_item" | "trait_item" | "mod_item") {
                if let Some(body) = ch.child_by_field_name("body") {
                    extract_rust(body, Some(&name), impls, sp);
                }
            }
        }
    }
}

fn extract_python(n: Node<'_>, cls: Option<&str>, sp: &mut Spans<'_>) {
    for ch in kids(n) {
        let Some(inner) = (if ch.kind() == "decorated_definition" {
            ch.child_by_field_name("definition")
        } else {
            Some(ch)
        }) else {
            continue;
        };
        if cls.is_none() && inner.kind() == "import_statement" {
            if let Some(raw) = txt(inner, sp.1) {
                let body = raw.trim().strip_prefix("import").unwrap_or(raw);
                sp.node("import", compact_py_import_spec(body), ch);
            }
        } else if cls.is_none() && inner.kind() == "import_from_statement" {
            let m = fld(inner, "module_name", sp.1)
                .map(compact)
                .unwrap_or_default();
            let ns: Vec<_> = fld_all(inner, "name", sp.1)
                .into_iter()
                .map(compact_py_import_spec)
                .collect();
            let name = match (m.is_empty(), ns.is_empty()) {
                (true, _) => ns.join(","),
                (false, true) => m,
                (false, false) => format!("{m}.{}", ns.join(",")),
            };
            sp.node("import", name, ch);
        } else if let Some((k, raw)) = decl_identity(AstLanguage::Python, ch, sp.1) {
            if k == "var" && cls.is_some() {
                continue;
            }
            let name = cls.map_or(raw.clone(), |p| format!("{p}.{raw}"));
            sp.node(k, name.clone(), ch);
            if inner.kind() == "class_definition" {
                if let Some(body) = inner.child_by_field_name("body") {
                    extract_python(body, Some(&name), sp);
                }
            }
        }
    }
}

fn extract_ts(root: Node<'_>, sp: &mut Spans<'_>) {
    for ch in kids(root) {
        let Some(inner) = unwrap_ts(ch) else {
            continue;
        };
        if inner.kind() == "import_statement" {
            if let Some(raw) = fld(inner, "source", sp.1) {
                sp.node("import", raw.trim_matches(['"', '\'']), ch);
            }
        } else if matches!(inner.kind(), "lexical_declaration" | "variable_declaration") {
            let k = ts_var_kind(inner, sp.1);
            for d in kids(inner) {
                if d.kind() == "variable_declarator" {
                    if let Some(n) = ident_fld(d, "name", sp.1) {
                        sp.node(k, n, ch);
                    }
                }
            }
        } else if let Some((k, name)) = decl_identity(AstLanguage::TypeScript, ch, sp.1) {
            sp.node(k, name.clone(), ch);
            if k == "class" {
                if let Some(body) = inner.child_by_field_name("body") {
                    for m in kids(body) {
                        if m.kind() == "method_definition" {
                            if let Some(mn) = fld(m, "name", sp.1) {
                                sp.node("method", format!("{name}.{mn}"), m);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn extract_go(root: Node<'_>, sp: &mut Spans<'_>) {
    for ch in kids(root) {
        match ch.kind() {
            "function_declaration" | "method_declaration" => {
                if let Some((k, n)) = decl_identity(AstLanguage::Go, ch, sp.1) {
                    sp.node(k, n, ch);
                }
            }
            "import_declaration" => {
                for spec in go_import_spec_nodes(ch) {
                    if let Some(raw) = fld(spec, "path", sp.1) {
                        let u = raw.trim_matches(['"', '`']);
                        let n = fld(spec, "name", sp.1)
                            .map_or_else(|| u.into(), |a| format!("{a}:{u}"));
                        sp.node("import", n, spec);
                    }
                }
            }
            "type_declaration" | "const_declaration" | "var_declaration" => {
                let lbl = &ch.kind()[..ch.kind().find('_').unwrap_or(3)];
                for node in kids(ch) {
                    if matches!(
                        node.kind(),
                        "type_spec" | "type_alias" | "const_spec" | "var_spec"
                    ) {
                        for n in fld_all(node, "name", sp.1) {
                            sp.node(lbl, n, node);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic Syntax/AST-Aware Semantic K-Merge
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ItemKey {
    Header(String),
    GoImports,
    Import(String),
    CommentedImport(String),
    Decl(&'static str, String),
    Other(String, String),
}

impl ItemKey {
    fn tier(&self) -> u8 {
        match self {
            Self::Header(_) => 0,
            Self::GoImports | Self::Import(_) | Self::CommentedImport(_) => 1,
            _ => 2,
        }
    }
}

type SlotKey = (ItemKey, usize);
type AstItem = (ItemKey, String);

/// Perform deterministic AST-aware 3-way (or N-way iterative) semantic `K-Merge`.
///
/// Returns `Some(merged_bytes)` when cleanly resolved and post-merge syntax validation
/// succeeds with zero `tree-sitter` errors, or `None` to fail closed to `G57`.
pub fn merge_ast_semantic(
    path: &str,
    adds: &[Option<&[u8]>],
    removes: &[Option<&[u8]>],
) -> Option<Vec<u8>> {
    let lang = AstLanguage::from_path(path)?;
    if adds.is_empty() || adds.len() != removes.len() + 1 || adds.iter().any(Option::is_none) {
        return None;
    }
    let eol = detect_line_ending(adds);
    if lang == AstLanguage::Json {
        return merge_json_ast(adds, removes, eol);
    }
    let first_raw = strip_utf8_bom(adds[0]?);
    let first_str = std::str::from_utf8(first_raw).ok()?;
    parse_checked(lang, first_raw)?;
    if removes.is_empty() {
        return Some(first_raw.to_vec());
    }
    let mut had_nl = first_str.ends_with('\n');
    let mut cur = first_str.replace("\r\n", "\n");
    for i in 0..removes.len() {
        let base_raw = removes[i].map(strip_utf8_bom).unwrap_or(b"");
        let side_raw = strip_utf8_bom(adds[i + 1]?);
        let (base_str, side_str) = (
            std::str::from_utf8(base_raw).ok()?,
            std::str::from_utf8(side_raw).ok()?,
        );
        if !base_raw.is_empty() {
            parse_checked(lang, base_raw)?;
        }
        parse_checked(lang, side_raw)?;
        had_nl |= side_str.ends_with('\n');
        let (b_lf, s_lf) = (
            base_str.replace("\r\n", "\n"),
            side_str.replace("\r\n", "\n"),
        );
        cur = match three_way_eq(b_lf.as_str(), cur.as_str(), s_lf.as_str()) {
            Some(chosen) => chosen.to_string(),
            None => merge_items(
                lang,
                &decompose_source(lang, &b_lf)?,
                &decompose_source(lang, &cur)?,
                &decompose_source(lang, &s_lf)?,
            )?,
        };
    }
    if !cur.is_empty() && had_nl && !cur.ends_with('\n') {
        cur.push('\n');
    }
    let out = apply_eol(cur, eol);
    parse_checked(lang, &out)?;
    Some(out)
}

fn merge_json_ast(adds: &[Option<&[u8]>], removes: &[Option<&[u8]>], eol: &str) -> Option<Vec<u8>> {
    let parse_obj = |bytes: &[u8]| -> Option<Value> {
        let s = std::str::from_utf8(bytes).ok()?;
        let tree = (!s.trim().is_empty()).then(|| parse_checked(AstLanguage::Json, bytes))??;
        let dup = tree_any(tree.root_node(), |n| {
            let mut seen = BTreeSet::new();
            n.kind() == "object"
                && kids(n).into_iter().filter(|p| p.kind() == "pair").any(|p| {
                    fld(p, "key", s).is_some_and(|r| {
                        !seen.insert(serde_json::from_str::<String>(r).unwrap_or_else(|_| r.into()))
                    })
                })
        });
        (!dup).then(|| serde_json::from_slice(bytes).ok())?
    };
    let mut cur = parse_obj(strip_utf8_bom(adds[0]?))?;
    for i in 0..removes.len() {
        let side_val = parse_obj(strip_utf8_bom(adds[i + 1]?))?;
        cur = match removes[i].map(strip_utf8_bom) {
            Some(c) if !c.iter().all(u8::is_ascii_whitespace) => {
                let base_val = parse_obj(c)?;
                merge_json_value(&base_val, &cur, &side_val)?
            }
            _ => {
                let (Value::Object(o_map), Value::Object(t_map)) = (&cur, &side_val) else {
                    return None;
                };
                let mut out = o_map.clone();
                for (k, tv) in t_map {
                    match out.get(k) {
                        Some(ov) if ov != tv => return None,
                        Some(_) => {}
                        None => {
                            out.insert(k.clone(), tv.clone());
                        }
                    }
                }
                Value::Object(out)
            }
        };
    }
    let out = apply_eol(
        format!("{}\n", serde_json::to_string_pretty(&cur).ok()?),
        eol,
    );
    parse_checked(AstLanguage::Json, &out)?;
    Some(out)
}

fn is_comment(lang: AstLanguage, n: Node<'_>) -> bool {
    (lang == AstLanguage::Rust && matches!(n.kind(), "line_comment" | "block_comment"))
        || (lang != AstLanguage::Json && n.kind() == "comment")
}

fn is_inner_doc(lang: AstLanguage, n: Node<'_>, src: &str) -> bool {
    lang == AstLanguage::Rust
        && is_comment(lang, n)
        && txt(n, src)
            .is_some_and(|t| t.trim_start().starts_with("//!") || t.trim_start().starts_with("/*!"))
}

fn is_anonymous_key(k: &ItemKey) -> bool {
    matches!(
        k,
        ItemKey::Other(_, _) | ItemKey::Header(_) | ItemKey::CommentedImport(_)
    )
}

fn decl_namespaces(lang: AstLanguage, kind: &str) -> &'static [&'static str] {
    match lang {
        AstLanguage::Rust => match kind {
            "struct" | "enum" | "trait" | "type" | "mod" => &["type"],
            "fn" | "const" | "static" => &["value"],
            "macro" => &["macro"],
            _ => &[],
        },
        AstLanguage::TypeScript | AstLanguage::Tsx => match kind {
            "const" | "let" | "var" | "function" => &["value"],
            "class" | "enum" => &["value", "type"],
            "interface" | "type" => &["type"],
            _ => &[],
        },
        AstLanguage::Python => match kind {
            "def" | "class" | "var" => &["module"],
            _ => &[],
        },
        AstLanguage::Go => match kind {
            "func" | "type" | "const" | "var" => &["pkg"],
            "method" => &["method"],
            _ => &[],
        },
        AstLanguage::Json => &[],
    }
}

fn rust_use_root_prefix(mut arg: Node<'_>, src: &str) -> Option<String> {
    while arg.kind() == "use_as_clause" {
        arg = arg.child_by_field_name("path")?;
    }
    let raw = match arg.kind() {
        "scoped_use_list" | "scoped_identifier" => fld(arg, "path", src).map(compact),
        "use_list" => Some("{root}".to_string()),
        "use_wildcard" => {
            let t = compact(txt(arg, src)?);
            let trimmed = t.strip_suffix("::*").unwrap_or(&t);
            Some(trimmed.to_string())
        }
        _ => txt(arg, src).map(compact),
    }?;
    let clean = raw.trim_start_matches("::").trim_end_matches("::");
    if clean.is_empty() {
        Some("{root}".to_string())
    } else {
        Some(clean.to_string())
    }
}

fn classify_import_key(lang: AstLanguage, n: Node<'_>, src: &str, full: &str) -> ItemKey {
    match (lang, n.kind()) {
        (AstLanguage::Rust, "use_declaration") => {
            if let Some(arg) = n.child_by_field_name("argument") {
                if let Some(prefix) = rust_use_root_prefix(arg, src) {
                    return ItemKey::Import(format!("rs:{prefix}"));
                }
            }
            ItemKey::Other("use_declaration".into(), compact(full))
        }
        (AstLanguage::Python, "import_from_statement") => {
            if let Some(m) = fld(n, "module_name", src) {
                let comp = compact(m);
                if !comp.is_empty() {
                    return ItemKey::Import(format!("py:from:{comp}"));
                }
            }
            ItemKey::Other("import_from_statement".into(), compact(full))
        }
        (AstLanguage::Python, "import_statement") => {
            let mut c = n.walk();
            let names: Vec<Node<'_>> = n.children_by_field_name("name", &mut c).collect();
            if names.len() == 1 {
                let item = names[0];
                let mod_node = if item.kind() == "aliased_import" {
                    item.child_by_field_name("name")
                } else {
                    Some(item)
                };
                if let Some(m) = mod_node.and_then(|mn| txt(mn, src)) {
                    let comp = compact(m);
                    if !comp.is_empty() {
                        return ItemKey::Import(format!("py:import:{comp}"));
                    }
                }
            }
            ItemKey::Other("import_statement".into(), compact(full))
        }
        (AstLanguage::TypeScript | AstLanguage::Tsx, "import_statement") => {
            if let Some(raw) = fld(n, "source", src) {
                let spec = raw.trim_matches(['"', '\'']);
                if !spec.is_empty() {
                    return ItemKey::Import(format!("ts:from:{spec}"));
                }
            }
            ItemKey::Other("import_statement".into(), compact(full))
        }
        _ => ItemKey::Import(compact(full)),
    }
}

fn decompose_source(lang: AstLanguage, src: &str) -> Option<Vec<AstItem>> {
    if src.trim().is_empty() {
        return Some(Vec::new());
    }
    let tree = parse_checked(lang, src.as_bytes())?;
    let nodes = kids(tree.root_node());
    let end_pos = nodes.iter().try_fold(0usize, |pos, n| {
        src.get(pos..n.start_byte())?
            .trim()
            .is_empty()
            .then_some(n.end_byte())
    })?;
    if !src.get(end_pos..)?.trim().is_empty() {
        return None;
    }
    let mut items: Vec<(AstItem, usize, usize)> = Vec::new();
    let mut pending: Option<usize> = None;
    let mut pending_has_attr = false;
    for (idx, &n) in nodes.iter().enumerate() {
        if is_comment(lang, n) && pending.is_none() {
            if let Some((last, ls, lrow)) = items.last_mut() {
                if n.start_position().row == *lrow {
                    last.1 = src.get(*ls..n.end_byte())?.to_string();
                    *lrow = n.end_position().row;
                    continue;
                }
            }
        }
        let is_attr = (lang == AstLanguage::Rust && n.kind() == "attribute_item")
            || (matches!(lang, AstLanguage::TypeScript | AstLanguage::Tsx)
                && n.kind() == "decorator");
        if is_attr && nodes.get(idx + 1).is_some() {
            pending = pending.or(Some(n.start_byte()));
            pending_has_attr = true;
            continue;
        }
        if is_comment(lang, n) && !is_inner_doc(lang, n, src) && nodes.get(idx + 1).is_some() {
            if pending_has_attr {
                continue;
            }
            if nodes
                .get(idx + 1)
                .is_some_and(|nxt| nxt.start_position().row <= n.end_position().row + 1)
            {
                pending = pending.or(Some(n.start_byte()));
                continue;
            }
        }
        let start = pending.take().unwrap_or(n.start_byte());
        pending_has_attr = false;
        let text = src.get(start..n.end_byte())?.to_string();
        let key = classify_top(lang, n, src, &text);
        if key == ItemKey::GoImports {
            if let Some((prev, ps, prow)) = items.last_mut() {
                if prev.0 == ItemKey::GoImports {
                    prev.1 = src.get(*ps..n.end_byte())?.to_string();
                    *prow = n.end_position().row;
                    continue;
                }
            }
        }
        items.push(((key, text), start, n.end_position().row));
    }
    if let Some(start) = pending {
        if let Some(last) = nodes.last() {
            let text = src.get(start..last.end_byte())?.to_string();
            items.push((
                (ItemKey::Other("comment".into(), compact(&text)), text),
                start,
                last.end_position().row,
            ));
        }
    }
    Some(items.into_iter().map(|(it, _, _)| it).collect())
}

fn classify_top(lang: AstLanguage, n: Node<'_>, src: &str, full: &str) -> ItemKey {
    match (lang, n.kind()) {
        (AstLanguage::Rust, "inner_attribute_item") => {
            ItemKey::Header(format!("attr:{}", compact(full)))
        }
        _ if is_inner_doc(lang, n, src) => ItemKey::Header(format!("doc:{}", compact(full))),
        (AstLanguage::Go, "package_clause") => ItemKey::Header("package".into()),
        (AstLanguage::Go, "import_declaration") => {
            let t = full.trim_start();
            if tree_any(n, |x| x.kind() == "comment") || t.starts_with("//") || t.starts_with("/*")
            {
                ItemKey::CommentedImport(compact(full))
            } else {
                ItemKey::GoImports
            }
        }
        (AstLanguage::Rust, "use_declaration")
        | (AstLanguage::Python, "import_statement" | "import_from_statement")
        | (AstLanguage::TypeScript | AstLanguage::Tsx, "import_statement") => {
            classify_import_key(lang, n, src, full)
        }
        _ => match decl_identity(lang, n, src) {
            Some((k, name)) => ItemKey::Decl(k, name),
            None => ItemKey::Other(n.kind().into(), compact(full)),
        },
    }
}

fn index_side(items: &[AstItem]) -> (Vec<SlotKey>, BTreeMap<SlotKey, AstItem>) {
    let (mut seen, mut cnt, mut ord, mut map) = (
        BTreeSet::new(),
        BTreeMap::new(),
        Vec::new(),
        BTreeMap::new(),
    );
    for (key, text) in items {
        if matches!(key, ItemKey::Import(_)) && !seen.insert((key.clone(), compact(text))) {
            continue;
        }
        let n = cnt.entry(key.clone()).or_insert(0usize);
        let slot = (key.clone(), *n);
        *n += 1;
        ord.push(slot.clone());
        map.insert(slot, (key.clone(), text.clone()));
    }
    (ord, map)
}

fn check_same_namespace_kind_collisions(
    lang: AstLanguage,
    b_raw: &[AstItem],
    o_raw: &[AstItem],
    t_raw: &[AstItem],
) -> Option<()> {
    type NsMap<'a> = BTreeMap<(&'static str, &'a str), Vec<(&'static str, &'a str)>>;

    fn collect_ns<'a>(lang: AstLanguage, raw: &'a [AstItem]) -> NsMap<'a> {
        let mut out: NsMap<'a> = BTreeMap::new();
        for (key, text) in raw {
            if let ItemKey::Decl(kind, name) = key {
                for &ns in decl_namespaces(lang, kind) {
                    out.entry((ns, name.as_str()))
                        .or_default()
                        .push((*kind, text.as_str()));
                }
            }
        }
        out
    }

    let b_ns = collect_ns(lang, b_raw);
    let o_ns = collect_ns(lang, o_raw);
    let t_ns = collect_ns(lang, t_raw);

    let all_keys: BTreeSet<(&'static str, &str)> = b_ns
        .keys()
        .chain(o_ns.keys())
        .chain(t_ns.keys())
        .copied()
        .collect();

    for key in all_keys {
        let bv = b_ns.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let ov = o_ns.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let tv = t_ns.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let kinds: BTreeSet<&'static str> = bv
            .iter()
            .chain(ov.iter())
            .chain(tv.iter())
            .map(|(k, _)| *k)
            .collect();
        if kinds.len() > 1 {
            three_way_eq(bv, ov, tv)?;
        }
    }
    Some(())
}

fn merge_items(
    lang: AstLanguage,
    b_raw: &[AstItem],
    o_raw: &[AstItem],
    t_raw: &[AstItem],
) -> Option<String> {
    // 1. Fail closed if both sides modified anonymous/unkeyed items differently
    //    (covers delete-vs-modify and concurrent edits to headers, `const (...)`,
    //    `#![allow(...)]`, `export default`, `if __name__`, commented Go imports, etc.).
    fn anon_items(raw: &[AstItem]) -> Vec<(&ItemKey, &str)> {
        raw.iter()
            .filter(|(k, _)| is_anonymous_key(k))
            .map(|(k, t)| (k, t.as_str()))
            .collect()
    }
    let (b_anon, o_anon, t_anon) = (anon_items(b_raw), anon_items(o_raw), anon_items(t_raw));
    if o_anon != b_anon && t_anon != b_anon && o_anon != t_anon {
        return None;
    }

    // 2. Fail closed on same-namespace kind-change collisions (e.g., TS `const a` vs `let a`,
    //    Rust `struct Foo` vs `enum Foo` / `type Foo`).
    check_same_namespace_kind_collisions(lang, b_raw, o_raw, t_raw)?;

    let (b_ord, b_map) = index_side(b_raw);
    let (o_ord, mut o_map) = index_side(o_raw);
    let (t_ord, t_map) = index_side(t_raw);
    let dup_keys: BTreeSet<&ItemKey> = b_ord
        .iter()
        .chain(&o_ord)
        .chain(&t_ord)
        .filter(|(_, idx)| *idx == 1)
        .map(|(k, _)| k)
        .collect();
    for dk in dup_keys {
        fn vals<'a>(m: &'a BTreeMap<SlotKey, AstItem>, dk: &ItemKey) -> Vec<&'a str> {
            (0..)
                .map_while(|i| m.get(&(dk.clone(), i)).map(|(_, t)| t.as_str()))
                .collect()
        }
        three_way_eq(vals(&b_map, dk), vals(&o_map, dk), vals(&t_map, dk))?;
    }

    let mut res = BTreeMap::new();
    for k in &b_ord {
        let (bk, bt) = b_map.get(k)?;
        match (o_map.get(k), t_map.get(k)) {
            (Some((_, ot)), Some((_, tt))) => {
                let text = match three_way_eq(bt, ot, tt) {
                    Some(v) => v.clone(),
                    None if lang == AstLanguage::Go && *bk == ItemKey::GoImports => {
                        merge_go_imports(bt, ot, tt)?
                    }
                    None => return None,
                };
                if !(lang == AstLanguage::Go && *bk == ItemKey::GoImports && text.is_empty()) {
                    res.insert(k.clone(), (bk.clone(), text));
                }
            }
            (Some((_, ot)), None) if ot == bt => {}
            (None, Some((_, tt))) if tt == bt => {}
            (None, None) => {}
            _ => return None,
        }
    }

    let surv = |ord: &[SlotKey]| {
        ord.iter()
            .filter(|k| res.contains_key(*k))
            .cloned()
            .collect::<Vec<_>>()
    };
    let chosen = three_way_eq(surv(&b_ord), surv(&o_ord), surv(&t_ord))?;

    let mut skip_t = BTreeSet::new();
    for k in t_ord.iter().filter(|k| !b_map.contains_key(*k)) {
        if let Some((_, ot)) = o_map.get(k).cloned() {
            let (_, tt) = t_map.get(k)?;
            if ot == *tt {
                skip_t.insert(k.clone());
            } else if lang == AstLanguage::Go && k.0 == ItemKey::GoImports {
                o_map.insert(
                    k.clone(),
                    (ItemKey::GoImports, merge_go_imports("", &ot, tt)?),
                );
                skip_t.insert(k.clone());
            } else {
                return None;
            }
        }
    }

    let mut anc: BTreeMap<Option<SlotKey>, Vec<AstItem>> = BTreeMap::new();
    for (ord, map, skip) in [(&o_ord, &o_map, None), (&t_ord, &t_map, Some(&skip_t))] {
        let mut last = None;
        for k in ord {
            if res.contains_key(k) {
                last = Some(k.clone());
            } else if !b_map.contains_key(k) && skip.is_none_or(|s| !s.contains(k)) {
                anc.entry(last.clone())
                    .or_default()
                    .push(map.get(k)?.clone());
            }
        }
    }

    let mut merged = Vec::new();
    if let Some(mut leading) = anc.remove(&None) {
        leading.sort_by_key(|(k, _)| k.tier());
        merged.extend(leading);
    }
    for k in &chosen {
        merged.push(res.get(k)?.clone());
        if let Some(after) = anc.remove(&Some(k.clone())) {
            merged.extend(after);
        }
    }

    // Final post-merge same-namespace kind uniqueness check.
    let mut seen_ns_kind: BTreeMap<(&'static str, &str), &'static str> = BTreeMap::new();
    for (k, _) in &merged {
        if let ItemKey::Decl(kind, name) = k {
            for &ns in decl_namespaces(lang, kind) {
                if let Some(&prev_kind) = seen_ns_kind.get(&(ns, name.as_str())) {
                    if prev_kind != *kind {
                        return None;
                    }
                } else {
                    seen_ns_kind.insert((ns, name.as_str()), *kind);
                }
            }
        }
    }

    let mut out = String::new();
    for (idx, (k, text)) in merged.iter().enumerate() {
        if idx > 0 {
            let ct = k.tier();
            let same = merged[idx - 1].0.tier() == ct && ct < 2;
            out.push_str(if same { "\n" } else { "\n\n" });
        }
        out.push_str(text);
    }
    Some(out)
}

fn merge_go_imports(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let parse_specs = |s: &str| -> Option<(Vec<String>, BTreeMap<String, String>)> {
        if s.trim().is_empty() {
            return Some((Vec::new(), BTreeMap::new()));
        }
        let w = format!("package p\n{s}\n");
        let tree = parse_checked(AstLanguage::Go, w.as_bytes())?;
        if tree_any(tree.root_node(), |x| x.kind() == "comment") {
            return None;
        }
        let mut ord = Vec::new();
        let mut map = BTreeMap::new();
        for n in go_import_spec_nodes(tree.root_node()) {
            let pkg = fld(n, "path", &w)?.trim_matches(['"', '`']).to_string();
            let spec_txt = txt(n, &w)?.trim().to_string();
            if let Some(prev) = map.get(&pkg) {
                if prev != &spec_txt {
                    return None;
                }
                continue;
            }
            ord.push(pkg.clone());
            map.insert(pkg, spec_txt);
        }
        Some((ord, map))
    };

    let (b_ord, b_map) = parse_specs(base)?;
    let (o_ord, o_map) = parse_specs(ours)?;
    let (t_ord, t_map) = parse_specs(theirs)?;

    let mut merged = Vec::new();
    let mut emitted = BTreeSet::new();

    for pkg in &b_ord {
        let bt = b_map.get(pkg)?;
        match (o_map.get(pkg), t_map.get(pkg)) {
            (Some(ot), Some(tt)) => {
                let chosen = three_way_eq(bt, ot, tt)?;
                if emitted.insert(pkg.clone()) {
                    merged.push(chosen.clone());
                }
            }
            (Some(ot), None) if ot == bt => {}
            (None, Some(tt)) if tt == bt => {}
            (None, None) => {}
            _ => return None,
        }
    }

    for pkg in &o_ord {
        if b_map.contains_key(pkg) {
            continue;
        }
        let ot = o_map.get(pkg)?;
        if let Some(tt) = t_map.get(pkg) {
            if ot != tt {
                return None;
            }
        }
        if emitted.insert(pkg.clone()) {
            merged.push(ot.clone());
        }
    }

    for pkg in &t_ord {
        if b_map.contains_key(pkg) || o_map.contains_key(pkg) {
            continue;
        }
        let tt = t_map.get(pkg)?;
        if emitted.insert(pkg.clone()) {
            merged.push(tt.clone());
        }
    }

    match merged.as_slice() {
        [] => Some(String::new()),
        [one] => Some(format!("import {one}")),
        many => Some(format!("import (\n\t{}\n)", many.join("\n\t"))),
    }
}
