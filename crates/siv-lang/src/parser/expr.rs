use super::Parser;
use crate::error::{LangError, Result};
use crate::lexer::TokenKind;
use siv_ir::Span;
use siv_ir::ast::*;

impl Parser {
    // --- Precedence ladder: implies < or < and < not/quant < cmp < arith (+/-) < term (constant * x) < primary ---

    pub(super) fn parse_expr(&mut self) -> Result<Expr> {
        self.parse_implies_expr()
    }

    /// `implies_expr = or_expr [ "implies" implies_expr ]` (right-associative).
    fn parse_implies_expr(&mut self) -> Result<Expr> {
        let left = self.parse_or_expr()?;
        if self.eat_kw("implies") {
            let right = self.parse_implies_expr()?;
            let span = left.span.merge(&right.span);
            return Ok(Expr {
                kind: ExprKind::Implies(Box::new(left), Box::new(right)),
                span,
            });
        }
        Ok(left)
    }

    fn parse_or_expr(&mut self) -> Result<Expr> {
        let mut left = self.parse_and_expr()?;
        while self.eat_kw("or") {
            let right = self.parse_and_expr()?;
            let span = left.span.merge(&right.span);
            left = Expr {
                kind: ExprKind::Or(Box::new(left), Box::new(right)),
                span,
            };
        }
        Ok(left)
    }

    fn parse_and_expr(&mut self) -> Result<Expr> {
        let mut left = self.parse_not_expr()?;
        while self.eat_kw("and") {
            let right = self.parse_not_expr()?;
            let span = left.span.merge(&right.span);
            left = Expr {
                kind: ExprKind::And(Box::new(left), Box::new(right)),
                span,
            };
        }
        Ok(left)
    }

    fn parse_not_expr(&mut self) -> Result<Expr> {
        if self.at_kw("not") {
            let start = self.advance().span;
            let inner = self.parse_not_expr()?;
            let span = start.merge(&inner.span);
            return Ok(Expr {
                kind: ExprKind::Not(Box::new(inner)),
                span,
            });
        }
        if self.at_kw("exists") || self.at_kw("forall") {
            return self.parse_quant_expr(false);
        }
        self.parse_cmp_expr()
    }

    fn parse_quant_expr(&mut self, grouped: bool) -> Result<Expr> {
        let start = self.peek().span.clone();
        let kind = if self.eat_kw("exists") {
            // Keep `exists` contextual: an existing predicate named exists
            // can still appear as a comparison operand.
            if self.eat(&TokenKind::LParen) {
                let ty = self.parse_qual_ident()?;
                let end = self.expect(&TokenKind::RParen, "')'")?;
                return Ok(Expr {
                    kind: ExprKind::ExistsType(ty),
                    span: start.merge(&end),
                });
            }
            QuantKind::Exists
        } else {
            self.expect_kw("forall")?;
            QuantKind::Forall
        };
        let mut vars = vec![self.parse_var_decl()?];
        while self.eat(&TokenKind::Comma) {
            vars.push(self.parse_var_decl()?);
        }
        self.expect_kw("where")?;
        // Bare quantifiers require an explicit boundary before a binary connective.
        // A grouped quantifier already has a closing delimiter for the whole body.
        let body = if grouped {
            self.parse_expr()?
        } else {
            let body = self.parse_not_expr()?;
            if let TokenKind::Ident(op) = &self.peek().kind
                && matches!(op.as_str(), "and" | "or" | "implies")
            {
                return Err(self.error_here(format!(
                    "ambiguous scope of '{kind}' at '{op}'. Write '{kind} x: T where (P {op} Q)' for a compound body or '({kind} x: T where P) {op} Q' to combine the result"
                )));
            }
            body
        };
        let span = start.merge(&body.span);
        Ok(Expr {
            kind: ExprKind::Quant {
                kind,
                vars,
                body: Box::new(body),
            },
            span,
        })
    }

    fn parse_cmp_expr(&mut self) -> Result<Expr> {
        let first = self.parse_arith_expr()?;
        let mut rest = Vec::new();
        while let Some(op) = self.eat_cmp_op() {
            let rhs = self.parse_arith_expr()?;
            rest.push((op, rhs));
        }
        if rest.is_empty() {
            Ok(first)
        } else {
            let end_span = rest.last().unwrap().1.span.clone();
            let span = first.span.merge(&end_span);
            Ok(Expr {
                kind: ExprKind::CmpChain {
                    first: Box::new(first),
                    rest,
                },
                span,
            })
        }
    }

    fn eat_cmp_op(&mut self) -> Option<CmpOp> {
        let op = match &self.peek().kind {
            TokenKind::EqEq => Some(CmpOp::Eq),
            TokenKind::NotEq => Some(CmpOp::Ne),
            TokenKind::Lt => Some(CmpOp::Lt),
            TokenKind::Le => Some(CmpOp::Le),
            TokenKind::Gt => Some(CmpOp::Gt),
            TokenKind::Ge => Some(CmpOp::Ge),
            TokenKind::Ident(s) if s == "in" => Some(CmpOp::In),
            _ => None,
        };
        if op.is_some() {
            self.advance();
        }
        op
    }

    fn parse_arith_expr(&mut self) -> Result<Expr> {
        let mut left = self.parse_term()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => ArithOp::Add,
                TokenKind::Minus => ArithOp::Sub,
                _ => break,
            };
            self.advance();
            let right = self.parse_term()?;
            let span = left.span.merge(&right.span);
            left = Expr {
                kind: ExprKind::Arith {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<Expr> {
        let left = self.parse_primary()?;
        if self.peek().kind != TokenKind::Star {
            return Ok(left);
        }
        let nonlinear = "nonlinear multiplication is forbidden in .siv (write an integer literal or Int rule parameter on the left)";
        let operator = self.advance();
        let expr = Box::new(self.parse_primary()?);
        if self.peek().kind == TokenKind::Star {
            return Err(self.error_here(nonlinear.into()));
        }
        let span = left.span.merge(&expr.span);
        let kind = match left.kind {
            ExprKind::Literal(Literal::Int(coeff)) => ExprKind::Scale { coeff, expr },
            // Name resolution must prove this is an Int rule parameter.
            ExprKind::Var(param) => ExprKind::ParamScale { param, expr },
            _ => {
                return Err(LangError::Parse {
                    span: operator.span,
                    message: nonlinear.into(),
                });
            }
        };
        Ok(Expr { kind, span })
    }

    // --- Primary expressions ---

    fn parse_primary(&mut self) -> Result<Expr> {
        if self.peek().kind == TokenKind::LParen {
            return self.parse_paren_expr();
        }
        if self.peek().kind == TokenKind::LBracket {
            return self.parse_list_literal();
        }
        if let Some(lit_expr) = self.try_parse_scalar_literal() {
            return Ok(lit_expr);
        }
        if self.at_kw("acyclic") && self.peek_at(1).kind == TokenKind::LParen {
            return self.parse_acyclic_expr();
        }
        if self.at_kw("has") && self.peek_at(1).kind == TokenKind::LParen {
            return self.parse_has_expr();
        }
        if self.at_kw("count") && self.peek_at(1).kind == TokenKind::LParen {
            return self.parse_count_expr();
        }
        if (self.at_kw("sum") || self.at_kw("min") || self.at_kw("max"))
            && self.peek_at(1).kind == TokenKind::LParen
        {
            return self.parse_aggregate_expr();
        }
        self.parse_ident_or_call()
    }

    fn parse_paren_expr(&mut self) -> Result<Expr> {
        let start = self.advance().span;
        // Only parentheses directly enclosing the quantifier count. Parentheses
        // in a call, or around a larger expression, do not delimit its scope.
        let inner = if self.at_kw("forall")
            || (self.at_kw("exists") && !matches!(self.peek_at(1).kind, TokenKind::LParen))
        {
            self.parse_quant_expr(true)?
        } else {
            self.parse_expr()?
        };
        let end = self.expect(&TokenKind::RParen, "')'")?;
        Ok(Expr {
            kind: inner.kind,
            span: start.merge(&end),
        })
    }

    fn parse_list_literal(&mut self) -> Result<Expr> {
        let start = self.advance().span;
        let mut items = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBracket | TokenKind::Eof) {
            let (lit, _) = self.parse_literal()?;
            items.push(lit);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBracket, "']'")?;
        Ok(Expr {
            kind: ExprKind::List(items),
            span: start.merge(&end),
        })
    }

    fn try_parse_scalar_literal(&mut self) -> Option<Expr> {
        match &self.peek().kind {
            TokenKind::StringLit(_) => {
                let tok = self.advance();
                if let TokenKind::StringLit(s) = tok.kind {
                    return Some(Expr {
                        kind: ExprKind::Literal(Literal::String(s)),
                        span: tok.span,
                    });
                }
            }
            TokenKind::IntLit(n) => {
                let val = *n;
                let span = self.advance().span;
                return Some(Expr {
                    kind: ExprKind::Literal(Literal::Int(val)),
                    span,
                });
            }
            TokenKind::Minus => {
                if let TokenKind::IntLit(n) = self.peek_at(1).kind {
                    let start = self.advance().span;
                    let end = self.advance().span;
                    return Some(Expr {
                        kind: ExprKind::Literal(Literal::Int(-n)),
                        span: start.merge(&end),
                    });
                }
            }
            TokenKind::Ident(s) if s == "true" => {
                let span = self.advance().span;
                return Some(Expr {
                    kind: ExprKind::Literal(Literal::Bool(true)),
                    span,
                });
            }
            TokenKind::Ident(s) if s == "false" => {
                let span = self.advance().span;
                return Some(Expr {
                    kind: ExprKind::Literal(Literal::Bool(false)),
                    span,
                });
            }
            _ => {}
        }
        None
    }

    fn parse_acyclic_expr(&mut self) -> Result<Expr> {
        let start = self.advance().span;
        self.advance(); // '('
        let rel = self.parse_qual_ident()?;
        let end = self.expect(&TokenKind::RParen, "')'")?;
        Ok(Expr {
            kind: ExprKind::Acyclic(rel),
            span: start.merge(&end),
        })
    }

    fn parse_has_expr(&mut self) -> Result<Expr> {
        let start = self.advance().span;
        self.advance(); // '('
        let (target, _) = self.expect_ident()?;
        self.expect(&TokenKind::Dot, "'.'")?;
        let (field, _) = self.expect_ident()?;
        let kind = if target == "previous" && self.eat(&TokenKind::Dot) {
            ExprKind::HasPrevious {
                target: field,
                field: self.expect_ident()?.0,
            }
        } else {
            ExprKind::Has { target, field }
        };
        let end = self.expect(&TokenKind::RParen, "')'")?;
        Ok(Expr {
            kind,
            span: start.merge(&end),
        })
    }

    fn parse_count_expr(&mut self) -> Result<Expr> {
        let start = self.advance().span;
        self.advance(); // '('
        let var = self.parse_var_decl()?;
        let filter = if self.eat_kw("where") {
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };
        let end = self.expect(&TokenKind::RParen, "')'")?;
        Ok(Expr {
            kind: ExprKind::Count { var, filter },
            span: start.merge(&end),
        })
    }

    fn parse_aggregate_expr(&mut self) -> Result<Expr> {
        let tok = self.advance();
        let kind = match &tok.kind {
            TokenKind::Ident(s) if s == "sum" => AggKind::Sum,
            TokenKind::Ident(s) if s == "min" => AggKind::Min,
            _ => AggKind::Max,
        };
        self.advance(); // '('
        let value = Box::new(self.parse_arith_expr()?);
        self.expect_kw("for")?;
        let var = self.parse_var_decl()?;
        let filter = if self.eat_kw("where") {
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };
        let end = self.expect(&TokenKind::RParen, "')'")?;
        Ok(Expr {
            kind: ExprKind::Aggregate {
                kind,
                value,
                var,
                filter,
            },
            span: tok.span.merge(&end),
        })
    }

    fn parse_ident_or_call(&mut self) -> Result<Expr> {
        let qi = self.parse_qual_ident()?;
        if self.peek().kind == TokenKind::LParen {
            let args_start = self.advance().span;
            let args = self.parse_arg_list()?;
            let end = self.expect(&TokenKind::RParen, "')'")?;
            let span = qi.span.merge(&args_start).merge(&end);
            if qi.parts.len() == 2 {
                let mut parts = qi.parts;
                let method = parts.pop().unwrap();
                let receiver = parts.pop().unwrap();
                return Ok(Expr {
                    kind: ExprKind::MethodCall {
                        receiver,
                        method,
                        args,
                    },
                    span,
                });
            }
            return Ok(Expr {
                kind: ExprKind::Call { callee: qi, args },
                span,
            });
        }

        let span = qi.span.clone();
        match qi.parts.len() {
            1 => Ok(Expr {
                kind: ExprKind::Var(qi.parts.into_iter().next().unwrap()),
                span,
            }),
            2 => {
                let mut it = qi.parts.into_iter();
                let target = it.next().unwrap();
                let field = it.next().unwrap();
                Ok(Expr {
                    kind: ExprKind::FieldAccess { target, field },
                    span,
                })
            }
            _ => Ok(Expr {
                kind: ExprKind::Literal(Literal::EnumRef(qi)),
                span,
            }),
        }
    }

    fn parse_arg_list(&mut self) -> Result<Vec<Arg>> {
        let mut args = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
            let is_named = matches!(self.peek().kind, TokenKind::Ident(_))
                && self.peek_at(1).kind == TokenKind::Colon;
            if is_named {
                let (name, start) = self.expect_ident()?;
                self.advance(); // ':'
                let value = self.parse_expr()?;
                let span = start.merge(&value.span);
                args.push(Arg {
                    name: Some(name),
                    value,
                    span,
                });
            } else {
                let value = self.parse_expr()?;
                let span = value.span.clone();
                args.push(Arg {
                    name: None,
                    value,
                    span,
                });
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Ok(args)
    }

    pub(super) fn parse_literal(&mut self) -> Result<(Literal, Span)> {
        match &self.peek().kind {
            TokenKind::StringLit(_) => {
                let tok = self.advance();
                if let TokenKind::StringLit(s) = tok.kind {
                    Ok((Literal::String(s), tok.span))
                } else {
                    unreachable!()
                }
            }
            TokenKind::IntLit(n) => {
                let val = *n;
                let span = self.advance().span;
                Ok((Literal::Int(val), span))
            }
            TokenKind::Minus => {
                if let TokenKind::IntLit(n) = self.peek_at(1).kind {
                    let start = self.advance().span;
                    let end = self.advance().span;
                    Ok((Literal::Int(-n), start.merge(&end)))
                } else {
                    Err(self.error_here("expected integer after '-'".to_string()))
                }
            }
            TokenKind::Ident(s) if s == "true" => {
                let span = self.advance().span;
                Ok((Literal::Bool(true), span))
            }
            TokenKind::Ident(s) if s == "false" => {
                let span = self.advance().span;
                Ok((Literal::Bool(false), span))
            }
            TokenKind::Ident(_) => {
                let qi = self.parse_qual_ident()?;
                let span = qi.span.clone();
                Ok((Literal::EnumRef(qi), span))
            }
            _ => Err(self.error_here("expected literal".to_string())),
        }
    }
}
