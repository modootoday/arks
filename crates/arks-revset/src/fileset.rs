//! Clean-room Fileset parser & path matcher (`root:<path>`, globs, `|`, `&`, `~`).

use crate::ast::FilesetExpr;
use crate::error::RevsetError;
use crate::lexer::{Token, TokenKind, tokenize};

/// Maximum allowed nesting depth for parsed and evaluated Kinetic Fileset expressions.
pub const MAX_FILESET_DEPTH: usize = 64;

fn depth_exceeded_err(pos: usize) -> RevsetError {
    RevsetError::Syntax {
        pos,
        message: format!("expression nesting depth exceeds limit ({MAX_FILESET_DEPTH})"),
    }
}

/// Parse a Fileset expression such as `src/** & ~**/*.generated.rs` or `root:crates/arks`.
pub fn parse_fileset(input: &str) -> Result<FilesetExpr, RevsetError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(RevsetError::Syntax {
            pos: 0,
            message: "empty fileset expression".into(),
        });
    }
    let tokens = tokenize(trimmed)?;
    let mut p = FilesetParser {
        tokens,
        idx: 0,
        depth: 0,
    };
    let (expr, _height) = p.parse_union()?;
    if let Some(tok) = p.peek() {
        return Err(RevsetError::Syntax {
            pos: tok.pos,
            message: format!("unexpected token `{:?}` in fileset", tok.kind),
        });
    }
    Ok(expr)
}

fn check_fileset_ast_height(height: usize, pos: usize) -> Result<usize, RevsetError> {
    if height > MAX_FILESET_DEPTH {
        return Err(depth_exceeded_err(pos));
    }
    Ok(height)
}

/// Validate that a `FilesetExpr` AST does not exceed [`MAX_FILESET_DEPTH`].
pub fn validate_fileset_depth(expr: &FilesetExpr) -> Result<(), RevsetError> {
    validate_fileset_depth_inner(expr, 0)
}

fn validate_fileset_depth_inner(expr: &FilesetExpr, depth: usize) -> Result<(), RevsetError> {
    if depth > MAX_FILESET_DEPTH {
        return Err(depth_exceeded_err(0));
    }
    match expr {
        FilesetExpr::All
        | FilesetExpr::None
        | FilesetExpr::RootPrefix(_)
        | FilesetExpr::Glob(_) => Ok(()),
        FilesetExpr::Not(a) => {
            if depth >= MAX_FILESET_DEPTH {
                return Err(depth_exceeded_err(0));
            }
            validate_fileset_depth_inner(a, depth + 1)
        }
        FilesetExpr::Union(a, b)
        | FilesetExpr::Intersection(a, b)
        | FilesetExpr::Difference(a, b) => {
            if depth >= MAX_FILESET_DEPTH {
                return Err(depth_exceeded_err(0));
            }
            validate_fileset_depth_inner(a, depth + 1)?;
            validate_fileset_depth_inner(b, depth + 1)
        }
    }
}

/// Evaluate whether repository-relative `path` satisfies `expr`.
///
/// Enforces [`MAX_FILESET_DEPTH`]: expressions exceeding the depth bound fail closed
/// (`false`) without risking stack overflow.
pub fn matches_fileset(expr: &FilesetExpr, path: &str) -> bool {
    let norm = path.replace('\\', "/");
    let norm = norm.trim_start_matches("./");
    matches_fileset_depth(expr, norm, 0).unwrap_or(false)
}

fn matches_fileset_depth(expr: &FilesetExpr, norm: &str, depth: usize) -> Result<bool, ()> {
    if depth > MAX_FILESET_DEPTH {
        return Err(());
    }
    match expr {
        FilesetExpr::All => Ok(true),
        FilesetExpr::None => Ok(false),
        FilesetExpr::RootPrefix(prefix) => {
            let p = prefix.trim_matches('/');
            if p.is_empty() {
                Ok(true)
            } else {
                Ok(norm == p || norm.starts_with(&format!("{p}/")))
            }
        }
        FilesetExpr::Glob(pat) => Ok(match_glob_with_doublestar(pat, norm)),
        FilesetExpr::Union(a, b) => {
            let lhs = matches_fileset_depth(a, norm, depth + 1)?;
            if lhs {
                Ok(true)
            } else {
                matches_fileset_depth(b, norm, depth + 1)
            }
        }
        FilesetExpr::Intersection(a, b) => {
            let lhs = matches_fileset_depth(a, norm, depth + 1)?;
            if !lhs {
                Ok(false)
            } else {
                matches_fileset_depth(b, norm, depth + 1)
            }
        }
        FilesetExpr::Not(a) => Ok(!matches_fileset_depth(a, norm, depth + 1)?),
        FilesetExpr::Difference(a, b) => {
            let lhs = matches_fileset_depth(a, norm, depth + 1)?;
            if !lhs {
                Ok(false)
            } else {
                Ok(!matches_fileset_depth(b, norm, depth + 1)?)
            }
        }
    }
}

fn normalize_glob_str(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    replaced
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn strip_leading_dot_slash(mut s: &str) -> &str {
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s
}

fn is_empty_or_root_only(s: &str) -> bool {
    s.split('/').all(|seg| seg.is_empty() || seg == ".")
}

/// Match a repository-relative `path` against a glob `pattern` supporting:
/// - exact file paths (`Cargo.toml`) and bare or trailing-`/` directory prefixes
///   (`docs`, `docs/`, `crates/arks/src/cmd/`)
/// - `*` (within a single path segment), `?` (single non-`/` Unicode scalar value),
///   and `**` (zero or more path segments, plus inline `**` such as `src/**.rs`)
/// - cross-OS `\` -> `/` and leading `./` / `/` normalization
/// - fail-closed (`false`) behavior on empty, root-only (`"/"`, `"///"`), or
///   current-directory (`"."`, `"./"`) patterns or paths.
///
/// Pure deterministic helper with zero filesystem, network, process, or
/// wall-clock dependencies; safe under `--no-default-features --features wasm`.
pub fn match_glob_path(path: &str, pattern: &str) -> bool {
    let norm_path = normalize_glob_str(path);
    let norm_pat = normalize_glob_str(pattern);
    if norm_path.is_empty() || norm_pat.is_empty() {
        return false;
    }

    if !norm_pat.contains('*') && !norm_pat.contains('?') {
        return norm_path == norm_pat || norm_path.starts_with(&format!("{norm_pat}/"));
    }

    let had_trailing_slash = pattern.ends_with('/') || pattern.ends_with('\\');
    let effective_pat = if had_trailing_slash {
        format!("{norm_pat}/**")
    } else {
        norm_pat
    };

    if effective_pat.contains("**") {
        if effective_pat
            .split('/')
            .all(|seg| seg == "**" || !seg.contains("**"))
        {
            let mut pat_segs: Vec<&str> = effective_pat.split('/').collect();
            pat_segs.dedup_by(|a, b| *a == "**" && *b == "**");
            let path_segs: Vec<&str> = norm_path.split('/').collect();
            return match_segments(&pat_segs, &path_segs);
        }
        return match_inline_doublestar_chars(&effective_pat, &norm_path);
    }

    let pat_segs: Vec<&str> = effective_pat.split('/').collect();
    let path_segs: Vec<&str> = norm_path.split('/').collect();
    pat_segs.len() == path_segs.len()
        && pat_segs
            .iter()
            .zip(path_segs.iter())
            .all(|(ps, ts)| match_single_star_chars(ps, ts))
}

/// Glob matching supporting `**` multi-segment wildcards, `*`, and `?` over full UTF-8 chars.
pub fn match_glob_with_doublestar(pattern: &str, path: &str) -> bool {
    let pat = strip_leading_dot_slash(pattern);
    let path = strip_leading_dot_slash(path);
    if is_empty_or_root_only(pat) || is_empty_or_root_only(path) {
        return false;
    }
    if !pat.contains('*') && !pat.contains('?') {
        // Plain path or directory prefix matches exact file or subtree beneath it.
        let p = pat.trim_end_matches('/');
        if p.is_empty() || p == "." {
            return false;
        }
        return path == p || path.starts_with(&format!("{p}/"));
    }
    if pat.contains("**") {
        if pat.split('/').all(|seg| seg == "**" || !seg.contains("**")) {
            let mut pat_segs: Vec<&str> = pat.split('/').collect();
            pat_segs.dedup_by(|a, b| *a == "**" && *b == "**");
            let path_segs: Vec<&str> = path.split('/').collect();
            return match_segments(&pat_segs, &path_segs);
        }
        return match_inline_doublestar_chars(pat, path);
    }
    match_single_star_chars(pat, path)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    let n = path.len();
    let mut prev = vec![false; n + 1];
    let mut curr = vec![false; n + 1];
    prev[0] = true;
    for &pseg in pat {
        curr.fill(false);
        if pseg == "**" {
            curr[0] = prev[0];
            for j in 1..=n {
                curr[j] = prev[j] || curr[j - 1];
            }
        } else {
            for j in 1..=n {
                if prev[j - 1] && match_single_star_chars(pseg, path[j - 1]) {
                    curr[j] = true;
                }
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

fn match_single_star_chars(pat: &str, txt: &str) -> bool {
    let p_chars: Vec<char> = pat.chars().collect();
    let t_chars: Vec<char> = txt.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;

    while t < t_chars.len() {
        if p < p_chars.len() && p_chars[p] == '*' {
            p += 1;
            star_p = Some(p);
            star_t = t;
        } else if p < p_chars.len()
            && ((p_chars[p] == '?' && t_chars[t] != '/') || p_chars[p] == t_chars[t])
        {
            p += 1;
            t += 1;
        } else if let Some(sp) = star_p {
            if t_chars[star_t] == '/' {
                return false;
            }
            star_t += 1;
            t = star_t;
            p = sp;
        } else {
            return false;
        }
    }

    while p < p_chars.len() && p_chars[p] == '*' {
        p += 1;
    }
    p == p_chars.len()
}

#[derive(Clone, Copy)]
enum GlobAtom {
    DoubleStar,
    DoubleStarSlash,
    Star,
    AnyNonSlash,
    Lit(char),
}

fn match_inline_doublestar_chars(pat: &str, path: &str) -> bool {
    let mut atoms: Vec<GlobAtom> = Vec::new();
    let mut chars = pat.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                let mut count = 1usize;
                while matches!(chars.peek(), Some('*')) {
                    chars.next();
                    count += 1;
                }
                if count >= 2 {
                    let at_segment_start = atoms.is_empty()
                        || matches!(
                            atoms.last(),
                            Some(GlobAtom::Lit('/') | GlobAtom::DoubleStarSlash)
                        );
                    if at_segment_start && matches!(chars.peek(), Some('/')) {
                        chars.next();
                        if !matches!(atoms.last(), Some(GlobAtom::DoubleStarSlash)) {
                            atoms.push(GlobAtom::DoubleStarSlash);
                        }
                    } else if !matches!(atoms.last(), Some(GlobAtom::DoubleStar)) {
                        atoms.push(GlobAtom::DoubleStar);
                    }
                } else if !matches!(atoms.last(), Some(GlobAtom::DoubleStar | GlobAtom::Star)) {
                    atoms.push(GlobAtom::Star);
                }
            }
            '?' => atoms.push(GlobAtom::AnyNonSlash),
            other => atoms.push(GlobAtom::Lit(other)),
        }
    }

    let txt: Vec<char> = path.chars().collect();
    let n = txt.len();
    let mut prev = vec![false; n + 1];
    let mut curr = vec![false; n + 1];
    prev[0] = true;

    for atom in atoms {
        curr.fill(false);
        match atom {
            GlobAtom::DoubleStar => {
                curr[0] = prev[0];
                for j in 1..=n {
                    curr[j] = prev[j] || curr[j - 1];
                }
            }
            GlobAtom::DoubleStarSlash => {
                let mut prefix_any = prev[0];
                curr[0] = prev[0];
                for j in 1..=n {
                    curr[j] = prev[j] || (txt[j - 1] == '/' && prefix_any);
                    prefix_any |= prev[j];
                }
            }
            GlobAtom::Star => {
                curr[0] = prev[0];
                for j in 1..=n {
                    curr[j] = prev[j] || (txt[j - 1] != '/' && curr[j - 1]);
                }
            }
            GlobAtom::AnyNonSlash => {
                for j in 1..=n {
                    if prev[j - 1] && txt[j - 1] != '/' {
                        curr[j] = true;
                    }
                }
            }
            GlobAtom::Lit(expected) => {
                for j in 1..=n {
                    if prev[j - 1] && txt[j - 1] == expected {
                        curr[j] = true;
                    }
                }
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

struct FilesetParser {
    tokens: Vec<Token>,
    idx: usize,
    depth: usize,
}

impl FilesetParser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.idx)
    }

    fn next(&mut self) -> Option<Token> {
        if self.idx < self.tokens.len() {
            let t = self.tokens[self.idx].clone();
            self.idx += 1;
            Some(t)
        } else {
            None
        }
    }

    fn enter_depth(&mut self, pos: usize) -> Result<(), RevsetError> {
        if self.depth >= MAX_FILESET_DEPTH {
            return Err(depth_exceeded_err(pos));
        }
        self.depth += 1;
        Ok(())
    }

    fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_union(&mut self) -> Result<(FilesetExpr, usize), RevsetError> {
        let (mut lhs, mut lhs_h) = self.parse_inter()?;
        while let Some(op_pos) = self
            .peek()
            .and_then(|t| matches!(t.kind, TokenKind::Pipe).then_some(t.pos))
        {
            self.next();
            let (rhs, rhs_h) = self.parse_inter()?;
            lhs_h = check_fileset_ast_height(lhs_h.max(rhs_h).saturating_add(1), op_pos)?;
            lhs = FilesetExpr::Union(Box::new(lhs), Box::new(rhs));
        }
        Ok((lhs, lhs_h))
    }

    fn parse_inter(&mut self) -> Result<(FilesetExpr, usize), RevsetError> {
        let (mut lhs, mut lhs_h) = self.parse_diff()?;
        while let Some(op_pos) = self
            .peek()
            .and_then(|t| matches!(t.kind, TokenKind::Amp).then_some(t.pos))
        {
            self.next();
            let (rhs, rhs_h) = self.parse_diff()?;
            lhs_h = check_fileset_ast_height(lhs_h.max(rhs_h).saturating_add(1), op_pos)?;
            lhs = FilesetExpr::Intersection(Box::new(lhs), Box::new(rhs));
        }
        Ok((lhs, lhs_h))
    }

    fn parse_diff(&mut self) -> Result<(FilesetExpr, usize), RevsetError> {
        let (mut lhs, mut lhs_h) = self.parse_unary()?;
        while let Some(op_pos) = self
            .peek()
            .and_then(|t| matches!(t.kind, TokenKind::Tilde).then_some(t.pos))
        {
            self.next();
            let (rhs, rhs_h) = self.parse_unary()?;
            lhs_h = check_fileset_ast_height(lhs_h.max(rhs_h).saturating_add(1), op_pos)?;
            lhs = FilesetExpr::Difference(Box::new(lhs), Box::new(rhs));
        }
        Ok((lhs, lhs_h))
    }

    fn parse_unary(&mut self) -> Result<(FilesetExpr, usize), RevsetError> {
        if let Some(op_pos) = self
            .peek()
            .and_then(|t| matches!(t.kind, TokenKind::Tilde).then_some(t.pos))
        {
            self.enter_depth(op_pos)?;
            self.next();
            let inner = self.parse_unary();
            self.exit_depth();
            let (inner_expr, inner_h) = inner?;
            let h = check_fileset_ast_height(inner_h.saturating_add(1), op_pos)?;
            return Ok((FilesetExpr::Not(Box::new(inner_expr)), h));
        }
        self.parse_atom()
    }

    fn parse_atom(&mut self) -> Result<(FilesetExpr, usize), RevsetError> {
        let Some(tok) = self.next() else {
            return Err(RevsetError::Syntax {
                pos: 0,
                message: "unexpected end of fileset expression".into(),
            });
        };
        match tok.kind {
            TokenKind::LParen => {
                self.enter_depth(tok.pos)?;
                let inner = self.parse_union();
                self.exit_depth();
                let (inner_expr, inner_h) = inner?;
                match self.next() {
                    Some(Token {
                        kind: TokenKind::RParen,
                        ..
                    }) => Ok((inner_expr, inner_h)),
                    other => Err(RevsetError::Syntax {
                        pos: other.map(|t| t.pos).unwrap_or(tok.pos),
                        message: "expected `)` in fileset".into(),
                    }),
                }
            }
            TokenKind::Str(s) => Ok((atom_from_pattern(&s), 0)),
            TokenKind::Ident(ident) => {
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LParen)) {
                    self.next();
                    let out = match ident.as_str() {
                        "all" => FilesetExpr::All,
                        "none" => FilesetExpr::None,
                        "glob" => {
                            let arg = self.expect_string_or_ident(tok.pos)?;
                            FilesetExpr::Glob(arg)
                        }
                        "root" => {
                            let arg = self.expect_string_or_ident(tok.pos)?;
                            FilesetExpr::RootPrefix(arg)
                        }
                        other => {
                            return Err(RevsetError::UnknownFunction(other.to_string()));
                        }
                    };
                    match self.next() {
                        Some(Token {
                            kind: TokenKind::RParen,
                            ..
                        }) => Ok((out, 0)),
                        other => Err(RevsetError::Syntax {
                            pos: other.map(|t| t.pos).unwrap_or(tok.pos),
                            message: "expected `)` after fileset function".into(),
                        }),
                    }
                } else {
                    Ok((atom_from_pattern(&ident), 0))
                }
            }
            other => Err(RevsetError::Syntax {
                pos: tok.pos,
                message: format!("unexpected token `{other:?}` in fileset"),
            }),
        }
    }

    fn expect_string_or_ident(&mut self, fallback_pos: usize) -> Result<String, RevsetError> {
        match self.next() {
            Some(Token {
                kind: TokenKind::Str(s) | TokenKind::Ident(s),
                ..
            }) => Ok(s),
            other => Err(RevsetError::Syntax {
                pos: other.map(|t| t.pos).unwrap_or(fallback_pos),
                message: "expected string or path argument".into(),
            }),
        }
    }
}

fn atom_from_pattern(raw: &str) -> FilesetExpr {
    if let Some(rest) = raw.strip_prefix("root:") {
        FilesetExpr::RootPrefix(rest.to_string())
    } else if let Some(rest) = raw.strip_prefix("glob:") {
        FilesetExpr::Glob(rest.to_string())
    } else {
        FilesetExpr::Glob(raw.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_nesting_parse_and_eval_fail_closed() {
        let ok_parens = format!(
            "{}src/**{}",
            "(".repeat(MAX_FILESET_DEPTH),
            ")".repeat(MAX_FILESET_DEPTH)
        );
        assert!(parse_fileset(&ok_parens).is_ok());

        let over_parens = format!(
            "{}src/**{}",
            "(".repeat(MAX_FILESET_DEPTH + 1),
            ")".repeat(MAX_FILESET_DEPTH + 1)
        );
        match parse_fileset(&over_parens) {
            Err(RevsetError::Syntax { message, .. }) => {
                assert!(message.contains("expression nesting depth exceeds limit (64)"));
            }
            other => panic!("expected depth syntax error, got {other:?}"),
        }

        let huge_parens = "(".repeat(5000);
        assert!(matches!(
            parse_fileset(&huge_parens),
            Err(RevsetError::Syntax { .. })
        ));

        let ok_tilde = format!("{}src/**", "~".repeat(MAX_FILESET_DEPTH));
        let ok_tilde_expr = parse_fileset(&ok_tilde).unwrap();
        assert!(matches_fileset(&ok_tilde_expr, "src/lib.rs"));

        let over_tilde = format!("{}src/**", "~".repeat(MAX_FILESET_DEPTH + 1));
        assert!(matches!(
            parse_fileset(&over_tilde),
            Err(RevsetError::Syntax { .. })
        ));

        let huge_tilde = format!("{}src/**", "~".repeat(5000));
        assert!(matches!(
            parse_fileset(&huge_tilde),
            Err(RevsetError::Syntax { .. })
        ));

        let nested_not_parens = format!("{}src/**{}", "~(".repeat(40), ")".repeat(40));
        assert!(matches!(
            parse_fileset(&nested_not_parens),
            Err(RevsetError::Syntax { .. })
        ));

        // Programmatically constructed deep AST must fail closed in eval and depth validation,
        // including odd nesting depth so outer `Not` cannot flip fail-closed `false` to `true`.
        let mut deep_odd = FilesetExpr::Glob("src/**".into());
        for _ in 0..(MAX_FILESET_DEPTH + 1) {
            deep_odd = FilesetExpr::Not(Box::new(deep_odd));
        }
        assert!(!matches_fileset(&deep_odd, "src/lib.rs"));
        assert!(matches!(
            validate_fileset_depth(&deep_odd),
            Err(RevsetError::Syntax { .. })
        ));

        let mut deep_expr = FilesetExpr::Glob("src/**".into());
        for _ in 0..(MAX_FILESET_DEPTH + 20) {
            deep_expr = FilesetExpr::Not(Box::new(deep_expr));
        }
        assert!(!matches_fileset(&deep_expr, "src/lib.rs"));
        assert!(matches!(
            validate_fileset_depth(&deep_expr),
            Err(RevsetError::Syntax { .. })
        ));
    }

    #[test]
    fn malformed_and_edge_case_globs_never_panic() {
        // Empty quotes never match non-empty paths or paths starting with `/`.
        let empty_q = parse_fileset("\"\"").unwrap();
        assert!(!matches_fileset(&empty_q, "src/lib.rs"));
        assert!(!matches_fileset(&empty_q, "/src/lib.rs"));

        // Invalid glob char classes and unclosed brackets never panic.
        let rev_range = parse_fileset("\"src/[z-a].rs\"").unwrap();
        assert!(!matches_fileset(&rev_range, "src/a.rs"));
        assert!(matches_fileset(&rev_range, "src/[z-a].rs"));

        let unclosed_bracket = parse_fileset("\"src/[\"").unwrap();
        assert!(!matches_fileset(&unclosed_bracket, "src/a"));
        assert!(matches_fileset(&unclosed_bracket, "src/["));

        // Trailing backslash in unquoted or escaped quoted form never panics.
        let trailing_bs = parse_fileset(r"src/foo\").unwrap();
        assert!(!matches_fileset(&trailing_bs, "src/foo"));
        let quoted_bs = parse_fileset(r#""src/foo\\""#).unwrap();
        assert!(!matches_fileset(&quoted_bs, "src/foo"));

        // Escaped multi-byte UTF-8 inside quotes must never panic on char boundary.
        let escaped_utf8 = parse_fileset("\"src/\\é.rs\"").unwrap();
        assert!(matches_fileset(&escaped_utf8, "src/é.rs"));

        // Multi-byte UTF-8 `?` and `**` wildcards.
        let utf8_q = parse_fileset("src/caf?.rs").unwrap();
        assert!(matches_fileset(&utf8_q, "src/café.rs"));
        assert!(!matches_fileset(&utf8_q, "src/caf/a.rs"));

        let inline_ds = parse_fileset("src/**.rs").unwrap();
        assert!(matches_fileset(&inline_ds, "src/lib.rs"));
        assert!(matches_fileset(&inline_ds, "src/a/b/c.rs"));
        assert!(!matches_fileset(&inline_ds, "docs/lib.rs"));

        let lead_ds = parse_fileset("**/src/**.rs").unwrap();
        assert!(matches_fileset(&lead_ds, "src/a/b.rs"));
        assert!(matches_fileset(&lead_ds, "pkg/src/a/b.rs"));
        assert!(!matches_fileset(&lead_ds, "xsrc/a/b.rs"));
    }

    #[test]
    fn mixed_operator_chain_exceeding_max_fileset_depth_fails_closed() {
        let over_mixed = format!(
            "a{}{}",
            " ~ b".repeat(MAX_FILESET_DEPTH / 2 + 1),
            " & a".repeat(MAX_FILESET_DEPTH / 2 + 1)
        );
        assert!(matches!(
            parse_fileset(&over_mixed),
            Err(RevsetError::Syntax { .. })
        ));

        let at_limit = format!(
            "a{}{}",
            " ~ b".repeat(MAX_FILESET_DEPTH / 2),
            " & a".repeat(MAX_FILESET_DEPTH / 2)
        );
        let parsed = parse_fileset(&at_limit).unwrap();
        assert!(validate_fileset_depth(&parsed).is_ok());
        assert!(matches_fileset(&parsed, "a"));
    }
}
