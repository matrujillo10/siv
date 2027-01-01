mod composition;
mod decls;
mod expr;
mod governance;

use crate::error::{LangError, Result};
use crate::lexer::{Token, TokenKind, tokenize};
use siv_ir::Span;
use siv_ir::ast::*;

pub fn parse_file(file: &str, src: &str) -> Result<SivFile> {
    let tokens = tokenize(file, src)?;
    let mut parser = Parser { tokens, pos: 0 };
    parser.parse_siv_file(file)
}

pub(super) struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    pub(super) fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    pub(super) fn peek_at(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    pub(super) fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    pub(super) fn at_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    pub(super) fn at_kw(&self, kw: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(s) if s == kw)
    }

    pub(super) fn eat_kw(&mut self, kw: &str) -> bool {
        if self.at_kw(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    pub(super) fn expect_kw(&mut self, kw: &str) -> Result<Span> {
        if self.at_kw(kw) {
            Ok(self.advance().span)
        } else {
            Err(self.error_here(format!("expected keyword '{kw}'")))
        }
    }

    pub(super) fn eat(&mut self, kind: &TokenKind) -> bool {
        if &self.peek().kind == kind {
            self.advance();
            true
        } else {
            false
        }
    }

    pub(super) fn expect(&mut self, kind: &TokenKind, label: &str) -> Result<Span> {
        if &self.peek().kind == kind {
            Ok(self.advance().span)
        } else {
            Err(self.error_here(format!("expected {label}")))
        }
    }

    pub(super) fn expect_ident(&mut self) -> Result<(String, Span)> {
        match &self.peek().kind {
            TokenKind::Ident(_) => {
                let tok = self.advance();
                if let TokenKind::Ident(s) = tok.kind {
                    Ok((s, tok.span))
                } else {
                    unreachable!()
                }
            }
            _ => Err(self.error_here("expected identifier".to_string())),
        }
    }

    pub(super) fn expect_string(&mut self) -> Result<(String, Span)> {
        match &self.peek().kind {
            TokenKind::StringLit(_) => {
                let tok = self.advance();
                if let TokenKind::StringLit(s) = tok.kind {
                    Ok((s, tok.span))
                } else {
                    unreachable!()
                }
            }
            _ => Err(self.error_here("expected string literal".to_string())),
        }
    }

    pub(super) fn error_here(&self, message: String) -> LangError {
        LangError::Parse {
            span: self.peek().span.clone(),
            message,
        }
    }

    pub(super) fn parse_qual_ident(&mut self) -> Result<QualIdent> {
        let (first, start_span) = self.expect_ident()?;
        let mut parts = vec![first];
        let mut end_span = start_span.clone();
        while self.eat(&TokenKind::Dot) {
            let (next, s) = self.expect_ident()?;
            parts.push(next);
            end_span = s;
        }
        Ok(QualIdent::new(parts, start_span.merge(&end_span)))
    }

    fn parse_siv_file(&mut self, file: &str) -> Result<SivFile> {
        let mut declarations = Vec::new();
        while !self.at_eof() {
            declarations.push(self.parse_declaration()?);
        }
        Ok(SivFile {
            path: file.to_string(),
            declarations,
        })
    }

    fn parse_declaration(&mut self) -> Result<Declaration> {
        if self.at_kw("metamodel") {
            Ok(Declaration::Metamodel(self.parse_metamodel()?))
        } else if self.at_kw("predicate") {
            Ok(Declaration::Predicate(self.parse_predicate()?))
        } else if self.at_kw("rule") || self.at_kw("prohibition") || self.at_kw("temporal") {
            Ok(Declaration::Rule(self.parse_rule()?))
        } else if self.at_kw("opaque") {
            Ok(Declaration::OpaqueRule(self.parse_opaque_rule()?))
        } else if self.at_kw("ruleset") {
            Ok(Declaration::Ruleset(self.parse_ruleset()?))
        } else if self.at_kw("binder") {
            Ok(Declaration::Binder(self.parse_binder()?))
        } else if self.at_kw("exceptions") {
            Ok(Declaration::Exceptions(self.parse_exceptions()?))
        } else if self.at_kw("scenario") {
            Ok(Declaration::Scenario(self.parse_scenario()?))
        } else if self.at_kw("governance") {
            Ok(Declaration::Governance(self.parse_governance()?))
        } else {
            Err(self.error_here(
                "expected top-level declaration ('metamodel', 'predicate', 'rule', 'prohibition', 'temporal', 'opaque', 'ruleset', 'binder', 'exceptions', 'scenario', or 'governance')".to_string(),
            ))
        }
    }
}
