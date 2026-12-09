//! Clean-room lexer for Kinetic Revsets and Filesets.

use crate::error::RevsetError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    At,
    Minus,
    Plus,
    ColonColon,
    DotDot,
    Pipe,
    Amp,
    Tilde,
    LParen,
    RParen,
    Comma,
    Ident(String),
    Str(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub pos: usize,
}

/// Tokenize a Revset or Fileset expression string.
pub fn tokenize(input: &str) -> Result<Vec<Token>, RevsetError> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let pos = i;
        match b {
            b'@' => {
                out.push(Token {
                    kind: TokenKind::At,
                    pos,
                });
                i += 1;
            }
            b'+' => {
                out.push(Token {
                    kind: TokenKind::Plus,
                    pos,
                });
                i += 1;
            }
            b'-' => {
                out.push(Token {
                    kind: TokenKind::Minus,
                    pos,
                });
                i += 1;
            }
            b'|' => {
                out.push(Token {
                    kind: TokenKind::Pipe,
                    pos,
                });
                i += 1;
            }
            b'&' => {
                out.push(Token {
                    kind: TokenKind::Amp,
                    pos,
                });
                i += 1;
            }
            b'~' => {
                out.push(Token {
                    kind: TokenKind::Tilde,
                    pos,
                });
                i += 1;
            }
            b'(' => {
                out.push(Token {
                    kind: TokenKind::LParen,
                    pos,
                });
                i += 1;
            }
            b')' => {
                out.push(Token {
                    kind: TokenKind::RParen,
                    pos,
                });
                i += 1;
            }
            b',' => {
                out.push(Token {
                    kind: TokenKind::Comma,
                    pos,
                });
                i += 1;
            }
            b':' if i + 1 < bytes.len() && bytes[i + 1] == b':' => {
                out.push(Token {
                    kind: TokenKind::ColonColon,
                    pos,
                });
                i += 2;
            }
            b'.' if i + 1 < bytes.len() && bytes[i + 1] == b'.' => {
                out.push(Token {
                    kind: TokenKind::DotDot,
                    pos,
                });
                i += 2;
            }
            b'"' | b'\'' => {
                let quote = b;
                i += 1;
                let mut val = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let ch = bytes[i];
                    if ch == b'\\' && i + 1 < bytes.len() {
                        i += 1;
                        let Some(next_ch) = input[i..].chars().next() else {
                            break;
                        };
                        let esc = match next_ch {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            other => other,
                        };
                        val.push(esc);
                        i += next_ch.len_utf8();
                        continue;
                    }
                    if ch == quote {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if let Some(c) = input[i..].chars().next() {
                        val.push(c);
                        i += c.len_utf8();
                    } else {
                        break;
                    }
                }
                if !closed {
                    return Err(RevsetError::Syntax {
                        pos,
                        message: "unterminated string literal".into(),
                    });
                }
                out.push(Token {
                    kind: TokenKind::Str(val),
                    pos,
                });
            }
            _ => {
                // Identifier / path / branch / glob token.
                // Stop before operators `::`, `..`, `|`, `&`, `~`, `(`, `)`, `,`, `+`, whitespace.
                // Allow `-` inside branch names (like `feat-1` or `k-abc`) EXCEPT when trailing
                // immediately before whitespace/end/operator where it acts as parent postfix `x-`!
                let start = i;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c.is_ascii_whitespace()
                        || matches!(
                            c,
                            b'|' | b'&' | b'~' | b'(' | b')' | b',' | b'+' | b'"' | b'\'' | b'@'
                        )
                    {
                        break;
                    }
                    if c == b':' && i + 1 < bytes.len() && bytes[i + 1] == b':' {
                        break;
                    }
                    if c == b'.' && i + 1 < bytes.len() && bytes[i + 1] == b'.' {
                        break;
                    }
                    if c == b'-' {
                        // Treat `-` as postfix parent operator if at end or next char is operator/space/`-`.
                        let next_is_ident = i + 1 < bytes.len()
                            && !bytes[i + 1].is_ascii_whitespace()
                            && !matches!(
                                bytes[i + 1],
                                b'|' | b'&' | b'~' | b'(' | b')' | b',' | b'+' | b'-' | b':' | b'.'
                            );
                        if !next_is_ident {
                            break;
                        }
                    }
                    i += 1;
                }
                if i == start {
                    let bad = input[i..].chars().next().unwrap_or('\0');
                    return Err(RevsetError::Syntax {
                        pos,
                        message: format!("unexpected character `{bad}`"),
                    });
                }
                out.push(Token {
                    kind: TokenKind::Ident(input[start..i].to_string()),
                    pos,
                });
            }
        }
    }

    Ok(out)
}
