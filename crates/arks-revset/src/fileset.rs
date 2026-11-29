//! Clean-room Fileset parser & path matcher (`root:<path>`, globs, `|`, `&`, `~`).

use crate::ast::FilesetExpr;
use crate::error::RevsetError;
use crate::lexer::{Token, TokenKind, tokenize};
use arks_kinetic::glob_match;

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
    let mut p = FilesetParser { tokens, idx: 0 };
    let expr = p.parse_union()?;
    if let Some(tok) = p.peek() {
        return Err(RevsetError::Syntax {
            pos: tok.pos,
            message: format!("unexpected token `{:?}` in fileset", tok.kind),
        });
    }
    Ok(expr)
}

/// Evaluate whether repository-relative `path` satisfies `expr`.
pub fn matches_fileset(expr: &FilesetExpr, path: &str) -> bool {
    let norm = path.replace('\\', "/");
    let norm = norm.trim_start_matches("./");
    match expr {
        FilesetExpr::All => true,
        FilesetExpr::None => false,
        FilesetExpr::RootPrefix(prefix) => {
            let p = prefix.trim_matches('/');
            if p.is_empty() {
                true
            } else {
                norm == p || norm.starts_with(&format!("{p}/"))
            }
        }
        FilesetExpr::Glob(pat) => match_glob_with_doublestar(pat, norm),
        FilesetExpr::Union(a, b) => matches_fileset(a, norm) || matches_fileset(b, norm),
        FilesetExpr::Intersection(a, b) => matches_fileset(a, norm) && matches_fileset(b, norm),
        FilesetExpr::Not(a) => !matches_fileset(a, norm),
        FilesetExpr::Difference(a, b) => matches_fileset(a, norm) && !matches_fileset(b, norm),
    }
}

/// Glob matching supporting `**` multi-segment wildcards, `*`, and `?`.
pub fn match_glob_with_doublestar(pattern: &str, path: &str) -> bool {
    let pat = pattern.trim_start_matches("./");
    if !pat.contains('*') && !pat.contains('?') {
        // Plain path or directory prefix matches exact file or subtree beneath it.
        let p = pat.trim_end_matches('/');
        return path == p || path.starts_with(&format!("{p}/"));
    }
    if pat.contains("**") {
        let pat_segs: Vec<&str> = pat.split('/').collect();
        let path_segs: Vec<&str> = path.split('/').collect();
        return match_segments(&pat_segs, &path_segs);
    }
    glob_match(pat, path)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    let (m, n) = (pat.len(), path.len());
    let mut dp = vec![vec![false; n + 1]; m + 1];
    dp[0][0] = true;
    for i in 1..=m {
        if pat[i - 1] == "**" {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=m {
        for j in 1..=n {
            if pat[i - 1] == "**" {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            } else if glob_match(pat[i - 1], path[j - 1]) {
                dp[i][j] = dp[i - 1][j - 1];
            }
        }
    }
    dp[m][n]
}

struct FilesetParser {
    tokens: Vec<Token>,
    idx: usize,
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

    fn parse_union(&mut self) -> Result<FilesetExpr, RevsetError> {
        let mut lhs = self.parse_inter()?;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Pipe)) {
            self.next();
            let rhs = self.parse_inter()?;
            lhs = FilesetExpr::Union(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_inter(&mut self) -> Result<FilesetExpr, RevsetError> {
        let mut lhs = self.parse_diff()?;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Amp)) {
            self.next();
            let rhs = self.parse_diff()?;
            lhs = FilesetExpr::Intersection(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_diff(&mut self) -> Result<FilesetExpr, RevsetError> {
        let mut lhs = self.parse_unary()?;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Tilde)) {
            self.next();
            let rhs = self.parse_unary()?;
            lhs = FilesetExpr::Difference(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<FilesetExpr, RevsetError> {
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Tilde)) {
            self.next();
            let inner = self.parse_unary()?;
            return Ok(FilesetExpr::Not(Box::new(inner)));
        }
        self.parse_atom()
    }

    fn parse_atom(&mut self) -> Result<FilesetExpr, RevsetError> {
        let Some(tok) = self.next() else {
            return Err(RevsetError::Syntax {
                pos: 0,
                message: "unexpected end of fileset expression".into(),
            });
        };
        match tok.kind {
            TokenKind::LParen => {
                let inner = self.parse_union()?;
                match self.next() {
                    Some(Token {
                        kind: TokenKind::RParen,
                        ..
                    }) => Ok(inner),
                    other => Err(RevsetError::Syntax {
                        pos: other.map(|t| t.pos).unwrap_or(tok.pos),
                        message: "expected `)` in fileset".into(),
                    }),
                }
            }
            TokenKind::Str(s) => Ok(atom_from_pattern(&s)),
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
                        }) => Ok(out),
                        other => Err(RevsetError::Syntax {
                            pos: other.map(|t| t.pos).unwrap_or(tok.pos),
                            message: "expected `)` after fileset function".into(),
                        }),
                    }
                } else {
                    Ok(atom_from_pattern(&ident))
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
