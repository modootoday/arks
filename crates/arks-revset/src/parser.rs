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
use crate::fileset::{MAX_FILESET_DEPTH, parse_fileset};
use crate::lexer::{Token, TokenKind, tokenize};

/// Maximum allowed nesting depth for parsed Kinetic Revset expressions.
pub const MAX_REVSET_DEPTH: usize = 64;

fn depth_exceeded_err(pos: usize, limit: usize) -> RevsetError {
    RevsetError::Syntax {
        pos,
        message: format!("expression nesting depth exceeds limit ({limit})"),
    }
}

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
        depth: 0,
    };
    let (expr, _height) = parser.parse_union()?;
    if let Some(tok) = parser.peek() {
        return Err(RevsetError::Syntax {
            pos: tok.pos,
            message: format!("unexpected trailing token `{:?}`", tok.kind),
        });
    }
    Ok(expr)
}

fn check_ast_height(height: usize, pos: usize) -> Result<usize, RevsetError> {
    if height > MAX_REVSET_DEPTH {
        return Err(depth_exceeded_err(pos, MAX_REVSET_DEPTH));
    }
    Ok(height)
}

struct Parser<'a> {
    input: &'a str,
    tokens: Vec<Token>,
    idx: usize,
    depth: usize,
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

    fn enter_depth(&mut self, pos: usize) -> Result<(), RevsetError> {
        if self.depth >= MAX_REVSET_DEPTH {
            return Err(depth_exceeded_err(pos, MAX_REVSET_DEPTH));
        }
        self.depth += 1;
        Ok(())
    }

    fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_union(&mut self) -> Result<(RevsetExpr, usize), RevsetError> {
        let (mut lhs, mut lhs_h) = self.parse_inter()?;
        while let Some(op_pos) = self
            .peek()
            .and_then(|t| matches!(t.kind, TokenKind::Pipe).then_some(t.pos))
        {
            self.next();
            let (rhs, rhs_h) = self.parse_inter()?;
            lhs_h = check_ast_height(lhs_h.max(rhs_h).saturating_add(1), op_pos)?;
            lhs = RevsetExpr::Union(Box::new(lhs), Box::new(rhs));
        }
        Ok((lhs, lhs_h))
    }

    fn parse_inter(&mut self) -> Result<(RevsetExpr, usize), RevsetError> {
        let (mut lhs, mut lhs_h) = self.parse_diff()?;
        while let Some(op_pos) = self
            .peek()
            .and_then(|t| matches!(t.kind, TokenKind::Amp).then_some(t.pos))
        {
            self.next();
            let (rhs, rhs_h) = self.parse_diff()?;
            lhs_h = check_ast_height(lhs_h.max(rhs_h).saturating_add(1), op_pos)?;
            lhs = RevsetExpr::Intersection(Box::new(lhs), Box::new(rhs));
        }
        Ok((lhs, lhs_h))
    }

    fn parse_diff(&mut self) -> Result<(RevsetExpr, usize), RevsetError> {
        let (mut lhs, mut lhs_h) = self.parse_range()?;
        while let Some(op_pos) = self
            .peek()
            .and_then(|t| matches!(t.kind, TokenKind::Tilde).then_some(t.pos))
        {
            self.next();
            let (rhs, rhs_h) = self.parse_range()?;
            lhs_h = check_ast_height(lhs_h.max(rhs_h).saturating_add(1), op_pos)?;
            lhs = RevsetExpr::Difference(Box::new(lhs), Box::new(rhs));
        }
        Ok((lhs, lhs_h))
    }

    fn parse_range(&mut self) -> Result<(RevsetExpr, usize), RevsetError> {
        // Support prefix `..y` (shorthand for `::y`) and `::y` (handled in parse_prefix).
        if let Some(op_pos) = self
            .peek()
            .and_then(|t| matches!(t.kind, TokenKind::DotDot).then_some(t.pos))
        {
            self.next();
            if self.starts_expr() {
                self.enter_depth(op_pos)?;
                let rhs = self.parse_prefix();
                self.exit_depth();
                let (rhs_expr, rhs_h) = rhs?;
                let h = check_ast_height(rhs_h.saturating_add(1), op_pos)?;
                return Ok((RevsetExpr::Ancestors(Box::new(rhs_expr)), h));
            }
            return Ok((RevsetExpr::All, 0));
        }

        let (lhs, lhs_h) = self.parse_prefix()?;
        let range_op = self.peek().and_then(|t| match t.kind {
            TokenKind::DotDot => Some((t.pos, true)),
            TokenKind::ColonColon => Some((t.pos, false)),
            _ => None,
        });
        match range_op {
            Some((op_pos, true)) => {
                self.enter_depth(op_pos)?;
                self.next();
                if self.starts_expr() {
                    let rhs = self.parse_prefix();
                    self.exit_depth();
                    let (rhs_expr, rhs_h) = rhs?;
                    let h = check_ast_height(lhs_h.max(rhs_h).saturating_add(1), op_pos)?;
                    Ok((RevsetExpr::Range(Box::new(lhs), Box::new(rhs_expr)), h))
                } else {
                    self.exit_depth();
                    // `lhs..` constructs `Difference(All, Ancestors(lhs))` (2 AST layers above `lhs`).
                    let h = check_ast_height(lhs_h.saturating_add(2), op_pos)?;
                    Ok((
                        RevsetExpr::Difference(
                            Box::new(RevsetExpr::All),
                            Box::new(RevsetExpr::Ancestors(Box::new(lhs))),
                        ),
                        h,
                    ))
                }
            }
            Some((op_pos, false)) => {
                self.enter_depth(op_pos)?;
                self.next();
                if self.starts_expr() {
                    let rhs = self.parse_prefix();
                    self.exit_depth();
                    let (rhs_expr, rhs_h) = rhs?;
                    let h = check_ast_height(lhs_h.max(rhs_h).saturating_add(1), op_pos)?;
                    Ok((RevsetExpr::DagRange(Box::new(lhs), Box::new(rhs_expr)), h))
                } else {
                    self.exit_depth();
                    let h = check_ast_height(lhs_h.saturating_add(1), op_pos)?;
                    Ok((RevsetExpr::Descendants(Box::new(lhs)), h))
                }
            }
            None => Ok((lhs, lhs_h)),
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

    fn parse_prefix(&mut self) -> Result<(RevsetExpr, usize), RevsetError> {
        let prefix_op = self.peek().and_then(|t| match t.kind {
            TokenKind::ColonColon => Some((t.pos, true)),
            TokenKind::Tilde => Some((t.pos, false)),
            _ => None,
        });
        if let Some((op_pos, is_ancestors)) = prefix_op {
            self.enter_depth(op_pos)?;
            self.next();
            let inner = self.parse_prefix();
            self.exit_depth();
            let (inner_expr, inner_h) = inner?;
            let h = check_ast_height(inner_h.saturating_add(1), op_pos)?;
            return Ok((
                if is_ancestors {
                    RevsetExpr::Ancestors(Box::new(inner_expr))
                } else {
                    RevsetExpr::Not(Box::new(inner_expr))
                },
                h,
            ));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<(RevsetExpr, usize), RevsetError> {
        let (mut expr, mut expr_h) = self.parse_atom()?;
        loop {
            let postfix_op = self.peek().and_then(|t| match t.kind {
                TokenKind::Minus => Some((t.pos, true)),
                TokenKind::Plus => Some((t.pos, false)),
                _ => None,
            });
            let Some((op_pos, is_parents)) = postfix_op else {
                break;
            };
            expr_h = check_ast_height(expr_h.saturating_add(1), op_pos)?;
            self.next();
            expr = if is_parents {
                RevsetExpr::Parents(Box::new(expr))
            } else {
                RevsetExpr::Children(Box::new(expr))
            };
        }
        Ok((expr, expr_h))
    }

    fn parse_atom(&mut self) -> Result<(RevsetExpr, usize), RevsetError> {
        let Some(tok) = self.next() else {
            return Err(RevsetError::Syntax {
                pos: self.input.len(),
                message: "unexpected end of revset expression".into(),
            });
        };
        match tok.kind {
            TokenKind::At => Ok((RevsetExpr::WorkingCopy, 0)),
            TokenKind::Str(s) => Ok((RevsetExpr::Symbol(s), 0)),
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
                        message: "expected `)`".into(),
                    }),
                }
            }
            TokenKind::Ident(name) => {
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LParen)) {
                    self.parse_function(name, tok.pos)
                } else {
                    Ok((RevsetExpr::Symbol(name), 0))
                }
            }
            other => Err(RevsetError::Syntax {
                pos: tok.pos,
                message: format!("unexpected token `{other:?}`"),
            }),
        }
    }

    fn parse_function(
        &mut self,
        name: String,
        fn_pos: usize,
    ) -> Result<(RevsetExpr, usize), RevsetError> {
        // Consume `(`.
        self.next();

        // Special handling for `file(<fileset>)` so raw fileset operators inside parens parse cleanly!
        if name == "file" {
            self.enter_depth(fn_pos)?;
            let res = self.parse_file_predicate(fn_pos);
            self.exit_depth();
            return Ok((res?, 0));
        }

        let zero_arg = matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen));

        match name.as_str() {
            "all" | "none" | "trunk" | "mutable" | "draft" | "immutable" | "conflicts"
            | "divergent" | "mine" | "verified" | "unverified" | "leased" => {
                if !zero_arg {
                    return Err(RevsetError::InvalidArgs {
                        func: name,
                        message: "expects 0 arguments".into(),
                    });
                }
                self.next();
                let leaf = match name.as_str() {
                    "all" => RevsetExpr::All,
                    "none" => RevsetExpr::None,
                    "trunk" => RevsetExpr::Trunk,
                    "mutable" | "draft" => RevsetExpr::Mutable,
                    "immutable" => RevsetExpr::Immutable,
                    "conflicts" => RevsetExpr::Conflicts,
                    "divergent" => RevsetExpr::Divergent,
                    "mine" => RevsetExpr::Mine,
                    "verified" => RevsetExpr::Verified,
                    "unverified" => RevsetExpr::Unverified,
                    "leased" => RevsetExpr::Leased,
                    _ => RevsetExpr::None,
                };
                Ok((leaf, 0))
            }
            "heads" => {
                self.enter_depth(fn_pos)?;
                let inner = if zero_arg {
                    Ok((RevsetExpr::All, 0))
                } else {
                    self.parse_union()
                };
                self.exit_depth();
                let (inner_expr, inner_h) = inner?;
                self.expect_rparen(&name, fn_pos)?;
                let h = check_ast_height(inner_h.saturating_add(1), fn_pos)?;
                Ok((RevsetExpr::Heads(Box::new(inner_expr)), h))
            }
            "roots" => {
                self.enter_depth(fn_pos)?;
                let inner = if zero_arg {
                    Ok((RevsetExpr::All, 0))
                } else {
                    self.parse_union()
                };
                self.exit_depth();
                let (inner_expr, inner_h) = inner?;
                self.expect_rparen(&name, fn_pos)?;
                let h = check_ast_height(inner_h.saturating_add(1), fn_pos)?;
                Ok((RevsetExpr::Roots(Box::new(inner_expr)), h))
            }
            "ancestors" => {
                self.enter_depth(fn_pos)?;
                let inner = self.parse_union();
                self.exit_depth();
                let (inner_expr, inner_h) = inner?;
                self.expect_rparen(&name, fn_pos)?;
                let h = check_ast_height(inner_h.saturating_add(1), fn_pos)?;
                Ok((RevsetExpr::Ancestors(Box::new(inner_expr)), h))
            }
            "descendants" => {
                self.enter_depth(fn_pos)?;
                let inner = self.parse_union();
                self.exit_depth();
                let (inner_expr, inner_h) = inner?;
                self.expect_rparen(&name, fn_pos)?;
                let h = check_ast_height(inner_h.saturating_add(1), fn_pos)?;
                Ok((RevsetExpr::Descendants(Box::new(inner_expr)), h))
            }
            "parents" => {
                self.enter_depth(fn_pos)?;
                let inner = self.parse_union();
                self.exit_depth();
                let (inner_expr, inner_h) = inner?;
                self.expect_rparen(&name, fn_pos)?;
                let h = check_ast_height(inner_h.saturating_add(1), fn_pos)?;
                Ok((RevsetExpr::Parents(Box::new(inner_expr)), h))
            }
            "children" => {
                self.enter_depth(fn_pos)?;
                let inner = self.parse_union();
                self.exit_depth();
                let (inner_expr, inner_h) = inner?;
                self.expect_rparen(&name, fn_pos)?;
                let h = check_ast_height(inner_h.saturating_add(1), fn_pos)?;
                Ok((RevsetExpr::Children(Box::new(inner_expr)), h))
            }
            "bookmark" => {
                let pat = if zero_arg {
                    None
                } else {
                    Some(self.expect_string_arg(&name, fn_pos)?)
                };
                self.expect_rparen(&name, fn_pos)?;
                Ok((RevsetExpr::Bookmark(pat), 0))
            }
            "lane" => {
                let lane = self.expect_string_arg(&name, fn_pos)?;
                self.expect_rparen(&name, fn_pos)?;
                Ok((RevsetExpr::Lane(Some(lane)), 0))
            }
            "lanes" => {
                if !zero_arg {
                    return Err(RevsetError::InvalidArgs {
                        func: name,
                        message: "expects 0 arguments".into(),
                    });
                }
                self.next();
                Ok((RevsetExpr::Lane(None), 0))
            }
            "author" => {
                let pat = self.expect_string_arg(&name, fn_pos)?;
                self.expect_rparen(&name, fn_pos)?;
                Ok((RevsetExpr::Author(pat), 0))
            }
            "description" => {
                let pat = self.expect_string_arg(&name, fn_pos)?;
                self.expect_rparen(&name, fn_pos)?;
                Ok((RevsetExpr::Description(pat), 0))
            }
            "change" => {
                let uid = self.expect_string_arg(&name, fn_pos)?;
                self.expect_rparen(&name, fn_pos)?;
                Ok((RevsetExpr::Change(uid), 0))
            }
            "agent" => {
                let pat = if zero_arg {
                    "*".to_string()
                } else {
                    self.expect_string_arg(&name, fn_pos)?
                };
                self.expect_rparen(&name, fn_pos)?;
                Ok((RevsetExpr::Agent(pat), 0))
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
        if let TokenKind::Str(s) = first_tok.kind
            && matches!(
                self.tokens.get(self.idx + 1).map(|t| &t.kind),
                Some(TokenKind::RParen)
            )
        {
            self.next();
            self.next();
            let fs = parse_fileset(&s)?;
            return Ok(RevsetExpr::File(fs));
        }
        let start_byte = first_tok.pos;
        let mut depth = 1usize;
        let mut close_pos = None;
        while let Some(tok) = self.next() {
            match tok.kind {
                TokenKind::LParen => {
                    depth += 1;
                    // Allow up to MAX_FILESET_DEPTH nested parens plus 1 inner fileset function call;
                    // `parse_fileset` enforces the exact nesting & AST height bound.
                    if depth > MAX_FILESET_DEPTH + 2 {
                        return Err(depth_exceeded_err(tok.pos, MAX_FILESET_DEPTH));
                    }
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_depth_err(res: Result<RevsetExpr, RevsetError>) {
        match res {
            Err(RevsetError::Syntax { message, .. }) => {
                assert!(
                    message.contains("expression nesting depth exceeds limit (64)"),
                    "unexpected syntax error message: {message}"
                );
            }
            other => panic!("expected depth syntax error, got {other:?}"),
        }
    }

    #[test]
    fn deep_parens_at_limit_succeeds_and_over_limit_fails_closed() {
        let ok = format!(
            "{}@{}",
            "(".repeat(MAX_REVSET_DEPTH),
            ")".repeat(MAX_REVSET_DEPTH)
        );
        assert_eq!(parse_revset(&ok).unwrap(), RevsetExpr::WorkingCopy);

        let over = format!(
            "{}@{}",
            "(".repeat(MAX_REVSET_DEPTH + 1),
            ")".repeat(MAX_REVSET_DEPTH + 1)
        );
        assert_depth_err(parse_revset(&over));
        assert_depth_err(parse_revset(&"(".repeat(5000)));
    }

    #[test]
    fn deep_prefix_and_postfix_fail_closed() {
        let ok_tilde = format!("{}@", "~".repeat(MAX_REVSET_DEPTH));
        assert!(parse_revset(&ok_tilde).is_ok());
        assert_depth_err(parse_revset(&format!(
            "{}@",
            "~".repeat(MAX_REVSET_DEPTH + 1)
        )));
        assert_depth_err(parse_revset(&format!("{}@", "~".repeat(5000))));

        let ok_anc = format!("{}@", "::".repeat(MAX_REVSET_DEPTH));
        assert!(parse_revset(&ok_anc).is_ok());
        assert_depth_err(parse_revset(&format!(
            "{}@",
            "::".repeat(MAX_REVSET_DEPTH + 1)
        )));
        assert_depth_err(parse_revset(&format!("{}@", "::".repeat(5000))));

        let ok_parents = format!("@{}", "-".repeat(MAX_REVSET_DEPTH));
        assert!(parse_revset(&ok_parents).is_ok());
        assert_depth_err(parse_revset(&format!(
            "@{}",
            "-".repeat(MAX_REVSET_DEPTH + 1)
        )));
        assert_depth_err(parse_revset(&format!("@{}", "-".repeat(5000))));

        let ok_children = format!("@{}", "+".repeat(MAX_REVSET_DEPTH));
        assert!(parse_revset(&ok_children).is_ok());
        assert_depth_err(parse_revset(&format!(
            "@{}",
            "+".repeat(MAX_REVSET_DEPTH + 1)
        )));
    }

    #[test]
    fn deep_functions_binary_chains_and_file_predicate_fail_closed() {
        let ok_fn = format!(
            "{}@{}",
            "heads(".repeat(MAX_REVSET_DEPTH),
            ")".repeat(MAX_REVSET_DEPTH)
        );
        assert!(parse_revset(&ok_fn).is_ok());
        let over_fn = format!(
            "{}@{}",
            "heads(".repeat(MAX_REVSET_DEPTH + 1),
            ")".repeat(MAX_REVSET_DEPTH + 1)
        );
        assert_depth_err(parse_revset(&over_fn));
        assert_depth_err(parse_revset(&format!(
            "{}@{}",
            "ancestors(".repeat(500),
            ")".repeat(500)
        )));

        let over_union = format!("{}@", "@ | ".repeat(MAX_REVSET_DEPTH + 1));
        assert_depth_err(parse_revset(&over_union));

        let over_file = format!(
            "file({}src/**{})",
            "(".repeat(MAX_FILESET_DEPTH + 1),
            ")".repeat(MAX_FILESET_DEPTH + 1)
        );
        assert_depth_err(parse_revset(&over_file));

        let over_file_tilde = format!("file({}src/**)", "~".repeat(MAX_FILESET_DEPTH + 1));
        assert_depth_err(parse_revset(&over_file_tilde));
    }

    #[test]
    fn utf8_escaped_string_literal_parses_cleanly() {
        let parsed = parse_revset("author(\"\\é\")").unwrap();
        assert_eq!(parsed, RevsetExpr::Author("é".into()));
    }

    #[test]
    fn mixed_operator_and_nested_paren_ast_height_never_exceeds_limit() {
        // Mixed zero-paren precedence chains that previously bypassed call-stack depth resets.
        let mixed = format!(
            "~~(@{}{})",
            "-".repeat(MAX_REVSET_DEPTH),
            " ~ @".repeat(MAX_REVSET_DEPTH)
        );
        assert_depth_err(parse_revset(&mixed));

        let mixed_bin = format!(
            "@{}{}",
            " ~ @".repeat(MAX_REVSET_DEPTH / 2 + 1),
            " & @".repeat(MAX_REVSET_DEPTH / 2 + 1)
        );
        assert_depth_err(parse_revset(&mixed_bin));

        // Open-ended `lhs..` adds 2 AST layers (`Difference(All, Ancestors(lhs))`).
        let open_range_over = format!("@{}..", "-".repeat(MAX_REVSET_DEPTH - 1));
        assert_depth_err(parse_revset(&open_range_over));
        let open_range_ok = format!("@{}..", "-".repeat(MAX_REVSET_DEPTH - 2));
        assert!(parse_revset(&open_range_ok).is_ok());

        // 64 nested parens around `all()` inside `file(...)` must parse cleanly.
        let ok_file_fn = format!(
            "file({}all(){})",
            "(".repeat(MAX_FILESET_DEPTH),
            ")".repeat(MAX_FILESET_DEPTH)
        );
        assert!(parse_revset(&ok_file_fn).is_ok());
    }

    #[test]
    fn lane_functions_parse() {
        assert_eq!(
            parse_revset("lane(la)").unwrap(),
            RevsetExpr::Lane(Some("la".into()))
        );
        assert_eq!(
            parse_revset("lane(\"feat/x\")").unwrap(),
            RevsetExpr::Lane(Some("feat/x".into()))
        );
        assert_eq!(parse_revset("lanes()").unwrap(), RevsetExpr::Lane(None));
        assert!(parse_revset("lane()").is_err());
        assert!(parse_revset("lanes(la)").is_err());
    }

    #[test]
    fn draft_alias_parses_to_mutable() {
        assert_eq!(parse_revset("draft()").unwrap(), RevsetExpr::Mutable);
        assert_eq!(
            parse_revset("draft() & ~conflicts()").unwrap(),
            parse_revset("mutable() & ~conflicts()").unwrap()
        );
        assert!(matches!(
            parse_revset("draft(1)"),
            Err(RevsetError::InvalidArgs { .. })
        ));
    }
}
