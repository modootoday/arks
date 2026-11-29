//! Clean-room recursive-descent precedence parser for Kinetic Revsets.
//!
//! Grammar (lowest to highest precedence):
//!   union    := inter ( '|' inter )*
//!   inter    := diff  ( '&' diff  )*
//!   diff     := range ( '~' range )*
//!   range    := prefix ( '..' prefix | '::' prefix? )?
//!   prefix   := '::' prefix | '~' prefix | postfix
//!   postfix  := atom ( '-' | '+' )*
//!   atom     := '@' | ident '(' args? ')' | ident | string | '(' union ')'

use crate::ast::RevsetExpr;
use crate::error::RevsetError;
use crate::fileset::parse_fileset;
use crate::lexer::{Token, TokenKind, tokenize};

/// Parse a Kinetic Revset string into a `RevsetExpr` AST.
pub fn parse_revset(input: &str) -> Result<RevsetExpr, RevsetError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(RevsetError::Syntax {
            pos: 0,
            message: "empty revset expression".into(),
        });
    }
    let tokens = tokenize(trimmed)?;
    let mut parser = Parser {
        input: trimmed,
        tokens,
        idx: 0,
    };
    let expr = parser.parse_union()?;
    if let Some(tok) = parser.peek() {
        return Err(RevsetError::Syntax {
            pos: tok.pos,
            message: format!("unexpected trailing token `{:?}`", tok.kind),
        });
    }
    Ok(expr)
}

struct Parser<'a> {
    input: &'a str,
    tokens: Vec<Token>,
    idx: usize,
}

impl Parser<'_> {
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

    fn parse_union(&mut self) -> Result<RevsetExpr, RevsetError> {
        let mut lhs = self.parse_inter()?;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Pipe)) {
            self.next();
            let rhs = self.parse_inter()?;
            lhs = RevsetExpr::Union(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_inter(&mut self) -> Result<RevsetExpr, RevsetError> {
        let mut lhs = self.parse_diff()?;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Amp)) {
            self.next();
            let rhs = self.parse_diff()?;
            lhs = RevsetExpr::Intersection(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_diff(&mut self) -> Result<RevsetExpr, RevsetError> {
        let mut lhs = self.parse_range()?;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Tilde)) {
            self.next();
            let rhs = self.parse_range()?;
            lhs = RevsetExpr::Difference(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_range(&mut self) -> Result<RevsetExpr, RevsetError> {
        // Support prefix `..y` (shorthand for `::y`) and `::y` (handled in parse_prefix).
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::DotDot)) {
            self.next();
            if self.starts_expr() {
                let rhs = self.parse_prefix()?;
                return Ok(RevsetExpr::Ancestors(Box::new(rhs)));
            }
            return Ok(RevsetExpr::All);
        }

        let lhs = self.parse_prefix()?;
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::DotDot) => {
                self.next();
                if self.starts_expr() {
                    let rhs = self.parse_prefix()?;
                    Ok(RevsetExpr::Range(Box::new(lhs), Box::new(rhs)))
                } else {
                    Ok(RevsetExpr::Difference(
                        Box::new(RevsetExpr::All),
                        Box::new(RevsetExpr::Ancestors(Box::new(lhs))),
                    ))
                }
            }
            Some(TokenKind::ColonColon) => {
                self.next();
                if self.starts_expr() {
                    let rhs = self.parse_prefix()?;
                    Ok(RevsetExpr::DagRange(Box::new(lhs), Box::new(rhs)))
                } else {
                    Ok(RevsetExpr::Descendants(Box::new(lhs)))
                }
            }
            _ => Ok(lhs),
        }
    }

    fn starts_expr(&self) -> bool {
        matches!(
            self.peek().map(|t| &t.kind),
            Some(
                TokenKind::At
                    | TokenKind::Ident(_)
                    | TokenKind::Str(_)
                    | TokenKind::LParen
                    | TokenKind::ColonColon
                    | TokenKind::Tilde
            )
        )
    }

    fn parse_prefix(&mut self) -> Result<RevsetExpr, RevsetError> {
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::ColonColon) => {
                self.next();
                let inner = self.parse_prefix()?;
                Ok(RevsetExpr::Ancestors(Box::new(inner)))
            }
            Some(TokenKind::Tilde) => {
                self.next();
                let inner = self.parse_prefix()?;
                Ok(RevsetExpr::Not(Box::new(inner)))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<RevsetExpr, RevsetError> {
        let mut expr = self.parse_atom()?;
        loop {
            match self.peek().map(|t| &t.kind) {
                Some(TokenKind::Minus) => {
                    self.next();
                    expr = RevsetExpr::Parents(Box::new(expr));
                }
                Some(TokenKind::Plus) => {
                    self.next();
                    expr = RevsetExpr::Children(Box::new(expr));
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_atom(&mut self) -> Result<RevsetExpr, RevsetError> {
        let Some(tok) = self.next() else {
            return Err(RevsetError::Syntax {
                pos: self.input.len(),
                message: "unexpected end of revset expression".into(),
            });
        };
        match tok.kind {
            TokenKind::At => Ok(RevsetExpr::WorkingCopy),
            TokenKind::Str(s) => Ok(RevsetExpr::Symbol(s)),
            TokenKind::LParen => {
                let inner = self.parse_union()?;
                match self.next() {
                    Some(Token {
                        kind: TokenKind::RParen,
                        ..
                    }) => Ok(inner),
                    other => Err(RevsetError::Syntax {
                        pos: other.map(|t| t.pos).unwrap_or(tok.pos),
                        message: "expected `)`".into(),
                    }),
                }
            }
            TokenKind::Ident(name) => {
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LParen)) {
                    self.parse_function(name, tok.pos)
                } else {
                    Ok(RevsetExpr::Symbol(name))
                }
            }
            other => Err(RevsetError::Syntax {
                pos: tok.pos,
                message: format!("unexpected token `{other:?}`"),
            }),
        }
    }

    fn parse_function(&mut self, name: String, fn_pos: usize) -> Result<RevsetExpr, RevsetError> {
        // Consume `(`.
        self.next();

        // Special handling for `file(<fileset>)` so raw fileset operators inside parens parse cleanly!
        if name == "file" {
            return self.parse_file_predicate(fn_pos);
        }

        let zero_arg = matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen));

        match name.as_str() {
            "all" | "none" | "trunk" | "mutable" | "immutable" | "conflicts" | "divergent"
            | "mine" | "verified" | "unverified" | "leased" => {
                if !zero_arg {
                    return Err(RevsetError::InvalidArgs {
                        func: name,
                        message: "expects 0 arguments".into(),
                    });
                }
                self.next();
                Ok(match name.as_str() {
                    "all" => RevsetExpr::All,
                    "none" => RevsetExpr::None,
                    "trunk" => RevsetExpr::Trunk,
                    "mutable" => RevsetExpr::Mutable,
                    "immutable" => RevsetExpr::Immutable,
                    "conflicts" => RevsetExpr::Conflicts,
                    "divergent" => RevsetExpr::Divergent,
                    "mine" => RevsetExpr::Mine,
                    "verified" => RevsetExpr::Verified,
                    "unverified" => RevsetExpr::Unverified,
                    "leased" => RevsetExpr::Leased,
                    _ => RevsetExpr::None,
                })
            }
            "heads" => {
                let inner = if zero_arg {
                    RevsetExpr::All
                } else {
                    self.parse_union()?
                };
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Heads(Box::new(inner)))
            }
            "roots" => {
                let inner = if zero_arg {
                    RevsetExpr::All
                } else {
                    self.parse_union()?
                };
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Roots(Box::new(inner)))
            }
            "ancestors" => {
                let inner = self.parse_union()?;
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Ancestors(Box::new(inner)))
            }
            "descendants" => {
                let inner = self.parse_union()?;
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Descendants(Box::new(inner)))
            }
            "parents" => {
                let inner = self.parse_union()?;
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Parents(Box::new(inner)))
            }
            "children" => {
                let inner = self.parse_union()?;
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Children(Box::new(inner)))
            }
            "bookmark" => {
                let pat = if zero_arg {
                    None
                } else {
                    Some(self.expect_string_arg(&name, fn_pos)?)
                };
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Bookmark(pat))
            }
            "author" => {
                let pat = self.expect_string_arg(&name, fn_pos)?;
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Author(pat))
            }
            "description" => {
                let pat = self.expect_string_arg(&name, fn_pos)?;
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Description(pat))
            }
            "change" => {
                let uid = self.expect_string_arg(&name, fn_pos)?;
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Change(uid))
            }
            "agent" => {
                let pat = if zero_arg {
                    "*".to_string()
                } else {
                    self.expect_string_arg(&name, fn_pos)?
                };
                self.expect_rparen(&name, fn_pos)?;
                Ok(RevsetExpr::Agent(pat))
            }
            _ => Err(RevsetError::UnknownFunction(name)),
        }
    }

    fn parse_file_predicate(&mut self, fn_pos: usize) -> Result<RevsetExpr, RevsetError> {
        // Capture raw slice inside `file(...)` with balanced parentheses.
        let Some(first_tok) = self.peek().cloned() else {
            return Err(RevsetError::Syntax {
                pos: fn_pos,
                message: "unterminated `file(...)`".into(),
            });
        };
        if matches!(first_tok.kind, TokenKind::RParen) {
            return Err(RevsetError::InvalidArgs {
                func: "file".into(),
                message: "expects a fileset pattern argument".into(),
            });
        }
        // Fast path: `file("src/** & ~**/*.generated.rs")` quoted string.
        if let TokenKind::Str(s) = first_tok.kind {
            if matches!(
                self.tokens.get(self.idx + 1).map(|t| &t.kind),
                Some(TokenKind::RParen)
            ) {
                self.next();
                self.next();
                let fs = parse_fileset(&s)?;
                return Ok(RevsetExpr::File(fs));
            }
        }
        let start_byte = first_tok.pos;
        let mut depth = 1usize;
        let mut close_pos = None;
        while let Some(tok) = self.next() {
            match tok.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        close_pos = Some(tok.pos);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end_byte) = close_pos else {
            return Err(RevsetError::Syntax {
                pos: fn_pos,
                message: "unterminated `file(...)`".into(),
            });
        };
        let raw_fs = &self.input[start_byte..end_byte];
        let fs = parse_fileset(raw_fs)?;
        Ok(RevsetExpr::File(fs))
    }

    fn expect_string_arg(&mut self, func: &str, fn_pos: usize) -> Result<String, RevsetError> {
        match self.next() {
            Some(Token {
                kind: TokenKind::Str(s) | TokenKind::Ident(s),
                ..
            }) => Ok(s),
            other => Err(RevsetError::InvalidArgs {
                func: func.to_string(),
                message: format!(
                    "expected pattern/identifier argument at byte {}",
                    other.map(|t| t.pos).unwrap_or(fn_pos)
                ),
            }),
        }
    }

    fn expect_rparen(&mut self, func: &str, fn_pos: usize) -> Result<(), RevsetError> {
        match self.next() {
            Some(Token {
                kind: TokenKind::RParen,
                ..
            }) => Ok(()),
            other => Err(RevsetError::InvalidArgs {
                func: func.to_string(),
                message: format!(
                    "expected `)` at byte {}",
                    other.map(|t| t.pos).unwrap_or(fn_pos)
                ),
            }),
        }
    }
}
