use crate::error::{LangError, Result};
use siv_ir::Span;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    // Literals & Identifiers
    Ident(String),
    StringLit(String),
    IntLit(i64),

    // Punctuation
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Colon,
    Comma,
    Dot,
    Question, // ?
    FatArrow, // =>
    Eq,       // =
    EqEq,     // ==
    NotEq,    // !=
    Lt,       // <
    Le,       // <=
    Gt,       // >
    Ge,       // >=
    Plus,     // +
    Minus,    // -
    Star,     // *

    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

pub fn tokenize(file: &str, src: &str) -> Result<Vec<Token>> {
    Lexer::new(file, src).run()
}

struct Lexer<'a> {
    src: &'a str,
    file: Arc<str>,
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Lexer<'a> {
    fn new(file: &str, src: &'a str) -> Self {
        Self {
            src,
            file: Arc::from(file),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn run(mut self) -> Result<Vec<Token>> {
        let mut tokens = Vec::new();

        while let Some(ch) = self.peek_char() {
            if ch.is_ascii_whitespace() {
                self.skip_whitespace();
                continue;
            }
            if self.starts_with("//") {
                self.skip_line_comment();
                continue;
            }

            let tok = match ch {
                '"' => self.lex_string()?,
                c if c.is_ascii_digit() => self.lex_number()?,
                c if c.is_ascii_alphabetic() || c == '_' => self.lex_ident(),
                _ => self.lex_symbol()?,
            };
            tokens.push(tok);
        }

        tokens.push(Token {
            kind: TokenKind::Eof,
            span: self.span_from(self.line, self.col, self.pos),
        });
        Ok(tokens)
    }

    // --- Cursor helpers ---

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek_char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.rest().starts_with(prefix)
    }

    fn advance_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn span_from(&self, start_line: usize, start_col: usize, start_pos: usize) -> Span {
        Span::new(
            Arc::clone(&self.file),
            start_line,
            start_col,
            start_pos,
            self.pos - start_pos,
        )
    }

    // --- Ignored trivia ---

    fn skip_whitespace(&mut self) {
        while matches!(self.peek_char(), Some(c) if c.is_ascii_whitespace()) {
            self.advance_char();
        }
    }

    fn skip_line_comment(&mut self) {
        while matches!(self.peek_char(), Some(c) if c != '\n') {
            self.advance_char();
        }
    }

    // --- Token scanners ---

    fn lex_string(&mut self) -> Result<Token> {
        let (start_pos, start_line, start_col) = (self.pos, self.line, self.col);
        self.advance_char(); // opening '"'

        let mut value = String::new();
        while let Some(c) = self.peek_char() {
            match c {
                '"' => {
                    self.advance_char();
                    return Ok(Token {
                        kind: TokenKind::StringLit(value),
                        span: self.span_from(start_line, start_col, start_pos),
                    });
                }
                '\n' => {
                    return Err(LangError::Lex {
                        span: self.span_from(start_line, start_col, start_pos),
                        message: "unterminated string literal".to_string(),
                    });
                }
                '\\' => {
                    self.advance_char(); // '\'
                    let (esc_pos, esc_line, esc_col) = (self.pos, self.line, self.col);
                    let Some(esc) = self.advance_char() else {
                        break;
                    };
                    match esc {
                        '"' => value.push('"'),
                        '\\' => value.push('\\'),
                        'n' => value.push('\n'),
                        't' => value.push('\t'),
                        'r' => value.push('\r'),
                        other => {
                            return Err(LangError::Lex {
                                span: self.span_from(esc_line, esc_col, esc_pos),
                                message: format!("unknown escape sequence '\\{other}'"),
                            });
                        }
                    }
                }
                _ => {
                    self.advance_char();
                    value.push(c);
                }
            }
        }

        Err(LangError::Lex {
            span: self.span_from(start_line, start_col, start_pos),
            message: "unterminated string literal".to_string(),
        })
    }

    fn lex_number(&mut self) -> Result<Token> {
        let (start_pos, start_line, start_col) = (self.pos, self.line, self.col);
        while matches!(self.peek_char(), Some(c) if c.is_ascii_digit()) {
            self.advance_char();
        }
        let raw = &self.src[start_pos..self.pos];
        let span = self.span_from(start_line, start_col, start_pos);
        let val = raw.parse::<i64>().map_err(|_| LangError::Lex {
            span: span.clone(),
            message: format!("integer literal out of range: '{raw}'"),
        })?;
        Ok(Token {
            kind: TokenKind::IntLit(val),
            span,
        })
    }

    fn lex_ident(&mut self) -> Token {
        let (start_pos, start_line, start_col) = (self.pos, self.line, self.col);
        while matches!(self.peek_char(), Some(c) if c.is_ascii_alphanumeric() || c == '_') {
            self.advance_char();
        }
        let ident = self.src[start_pos..self.pos].to_string();
        Token {
            kind: TokenKind::Ident(ident),
            span: self.span_from(start_line, start_col, start_pos),
        }
    }

    fn lex_symbol(&mut self) -> Result<Token> {
        let (start_pos, start_line, start_col) = (self.pos, self.line, self.col);

        // Two-character operators first (maximal munch)
        for (sym, kind) in [
            ("=>", TokenKind::FatArrow),
            ("==", TokenKind::EqEq),
            ("!=", TokenKind::NotEq),
            ("<=", TokenKind::Le),
            (">=", TokenKind::Ge),
        ] {
            if self.starts_with(sym) {
                self.advance_char();
                self.advance_char();
                return Ok(Token {
                    kind,
                    span: self.span_from(start_line, start_col, start_pos),
                });
            }
        }

        // Single-character punctuation
        let ch = self.advance_char().unwrap();
        let kind = match ch {
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            ':' => TokenKind::Colon,
            ',' => TokenKind::Comma,
            '.' => TokenKind::Dot,
            '?' => TokenKind::Question,
            '=' => TokenKind::Eq,
            '<' => TokenKind::Lt,
            '>' => TokenKind::Gt,
            '+' => TokenKind::Plus,
            '-' => TokenKind::Minus,
            '*' => TokenKind::Star,
            _ => {
                return Err(LangError::Lex {
                    span: self.span_from(start_line, start_col, start_pos),
                    message: format!("unexpected character '{ch}'"),
                });
            }
        };

        Ok(Token {
            kind,
            span: self.span_from(start_line, start_col, start_pos),
        })
    }
}
