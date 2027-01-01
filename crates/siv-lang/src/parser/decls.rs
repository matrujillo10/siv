use super::Parser;
use crate::error::{LangError, Result};
use crate::lexer::TokenKind;
use siv_ir::Span;
use siv_ir::ast::*;

impl Parser {
    // --- Metamodel ---

    pub(super) fn parse_metamodel(&mut self) -> Result<MetamodelDecl> {
        let start = self.expect_kw("metamodel")?;
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut members = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            if self.at_kw("enum") {
                members.push(MetamodelMember::Enum(self.parse_enum()?));
            } else if self.at_kw("entity") {
                members.push(MetamodelMember::Entity(self.parse_entity()?));
            } else if self.at_kw("subset") {
                members.push(MetamodelMember::Subset(self.parse_subset()?));
            } else if self.at_kw("relation") {
                members.push(MetamodelMember::Relation(self.parse_relation()?));
            } else {
                return Err(self.error_here(
                    "expected metamodel member ('enum', 'entity', 'subset', or 'relation')"
                        .to_string(),
                ));
            }
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(MetamodelDecl {
            name,
            members,
            span: start.merge(&end),
        })
    }

    fn parse_enum(&mut self) -> Result<EnumDecl> {
        let start = self.expect_kw("enum")?;
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut variants = Vec::new();
        let mut variant_spans = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            let (v, vspan) = self.expect_ident()?;
            variants.push(v);
            variant_spans.push(vspan);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        if variants.is_empty() {
            return Err(self.error_here("enum must declare at least one variant".to_string()));
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(EnumDecl {
            name,
            variants,
            variant_spans,
            span: start.merge(&end),
        })
    }

    fn parse_entity(&mut self) -> Result<EntityDecl> {
        let start = self.expect_kw("entity")?;
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut fields = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            let (fname, fstart) = self.expect_ident()?;
            let optional = self.eat(&TokenKind::Question);
            self.expect(&TokenKind::Colon, "':'")?;
            let (ty, fend) = self.parse_type_ref()?;
            fields.push(FieldDecl {
                name: fname,
                ty,
                optional,
                span: fstart.merge(&fend),
            });
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(EntityDecl {
            name,
            fields,
            span: start.merge(&end),
        })
    }

    fn parse_type_ref(&mut self) -> Result<(TypeRef, Span)> {
        let qi = self.parse_qual_ident()?;
        let span = qi.span.clone();
        if qi.parts.len() == 1 {
            match qi.parts[0].as_str() {
                "String" => return Ok((TypeRef::Prim(PrimType::String), span)),
                "Int" => return Ok((TypeRef::Prim(PrimType::Int), span)),
                "Bool" => return Ok((TypeRef::Prim(PrimType::Bool), span)),
                _ => {}
            }
        }
        Ok((TypeRef::Named(qi), span))
    }

    fn parse_prim_type(&mut self) -> Result<(PrimType, Span)> {
        let (name, span) = self.expect_ident()?;
        match name.as_str() {
            "String" => Ok((PrimType::String, span)),
            "Int" => Ok((PrimType::Int, span)),
            "Bool" => Ok((PrimType::Bool, span)),
            other => Err(LangError::Parse {
                span,
                message: format!(
                    "expected primitive type ('String', 'Int', or 'Bool'), found '{other}'"
                ),
            }),
        }
    }

    fn parse_subset(&mut self) -> Result<SubsetDecl> {
        let start = self.expect_kw("subset")?;
        let (name, _) = self.expect_ident()?;
        self.expect_kw("of")?;
        let parent = self.parse_qual_ident()?;
        let span = start.merge(&parent.span);
        Ok(SubsetDecl { name, parent, span })
    }

    fn parse_relation(&mut self) -> Result<RelationDecl> {
        let start = self.expect_kw("relation")?;
        let full = self.parse_qual_ident()?;
        if full.parts.len() < 2 {
            return Err(LangError::Parse {
                span: full.span,
                message: "relation must have receiver and name (e.g. 'Table.has(Column)')"
                    .to_string(),
            });
        }
        let mut parts = full.parts;
        let rel_name = parts.pop().unwrap();
        let receiver = QualIdent::new(parts, full.span.clone());

        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
            params.push(self.parse_qual_ident()?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RParen, "')'")?;
        Ok(RelationDecl {
            receiver,
            name: rel_name,
            params,
            span: start.merge(&end),
        })
    }

    // --- Predicate ---

    pub(super) fn parse_predicate(&mut self) -> Result<PredicateDecl> {
        let start = self.expect_kw("predicate")?;
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
            params.push(self.parse_var_decl()?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        self.expect(&TokenKind::Eq, "'='")?;
        let body = self.parse_expr()?;
        let span = start.merge(&body.span);
        Ok(PredicateDecl {
            name,
            params,
            body,
            span,
        })
    }

    pub(super) fn parse_var_decl(&mut self) -> Result<VarDecl> {
        let (name, start) = self.expect_ident()?;
        self.expect(&TokenKind::Colon, "':'")?;
        let ty = self.parse_qual_ident()?;
        let span = start.merge(&ty.span);
        Ok(VarDecl { name, ty, span })
    }

    // --- Rules ---

    fn parse_allow_baseline(&mut self, enabled: &mut bool) -> Result<()> {
        let span = self.expect_kw("allow")?;
        self.expect_kw("baseline")?;
        if *enabled {
            return Err(LangError::Parse {
                span,
                message: "duplicate 'allow baseline' in rule".to_string(),
            });
        }
        *enabled = true;
        Ok(())
    }

    fn parse_baseline_limit(&mut self) -> Result<BaselineLimit> {
        let current = self.parse_qual_ident()?;
        let [variable, field] = current.parts.as_slice() else {
            return Err(LangError::Parse {
                span: current.span,
                message: "expected a top-level subject and field, for example `f.complexity`"
                    .into(),
            });
        };
        self.expect(&TokenKind::Le, "`<=` in a baseline condition")?;
        let frozen = self.parse_qual_ident()?;
        if frozen.parts != ["baseline", variable, field] {
            return Err(LangError::Parse {
                span: frozen.span,
                message: format!(
                    "expected `baseline.{variable}.{field}` to compare the same field"
                ),
            });
        }
        Ok(BaselineLimit {
            variable: variable.clone(),
            field: field.clone(),
        })
    }

    pub(super) fn parse_rule(&mut self) -> Result<RuleDecl> {
        let start = self.peek().span.clone();
        let temporal = self.eat_kw("temporal");
        let prohibition = self.eat_kw("prohibition");
        self.expect_kw("rule")?;
        let name = self.parse_qual_ident()?;
        let params = if self.eat(&TokenKind::LParen) {
            let mut ps = Vec::new();
            while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
                let (pname, pstart) = self.expect_ident()?;
                self.expect(&TokenKind::Colon, "':'")?;
                let (ty, mut pend) = self.parse_prim_type()?;
                let default = if self.eat(&TokenKind::Eq) {
                    let (lit, lspan) = self.parse_literal()?;
                    pend = lspan;
                    Some(lit)
                } else {
                    None
                };
                ps.push(ParamDecl {
                    name: pname,
                    ty,
                    default,
                    span: pstart.merge(&pend),
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "')'")?;
            ps
        } else {
            Vec::new()
        };

        self.expect_kw("on")?;
        let mut metamodels = vec![self.parse_qual_ident()?];
        while self.eat(&TokenKind::Comma) {
            metamodels.push(self.parse_qual_ident()?);
        }
        self.expect(&TokenKind::LBrace, "'{'")?;

        let mut summary = None;
        let mut allow_baseline = false;
        let mut baseline_limit = None;
        let mut docs = None;
        let mut invariant = None;
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            if self.at_kw("allow") {
                self.parse_allow_baseline(&mut allow_baseline)?;
                if self.eat_kw("when") {
                    baseline_limit = Some(self.parse_baseline_limit()?);
                }
            } else if self.at_kw("summary") {
                let kw_span = self.advance().span;
                if summary.is_some() {
                    return Err(LangError::Parse {
                        span: kw_span,
                        message: "duplicate 'summary' in rule".to_string(),
                    });
                }
                let (s, _) = self.expect_string()?;
                summary = Some(s);
            } else if self.at_kw("docs") {
                let kw_span = self.advance().span;
                if docs.is_some() {
                    return Err(LangError::Parse {
                        span: kw_span,
                        message: "duplicate 'docs' in rule".to_string(),
                    });
                }
                let (d, _) = self.expect_string()?;
                docs = Some(d);
            } else if self.at_kw("invariant") {
                if invariant.is_some() {
                    return Err(self.error_here("duplicate 'invariant' block in rule".to_string()));
                }
                invariant = Some(self.parse_invariant_block(prohibition)?);
            } else {
                return Err(self.error_here(
                    "expected 'allow baseline', 'summary', 'docs', or 'invariant' inside rule body"
                        .to_string(),
                ));
            }
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        let span = start.merge(&end);

        Ok(RuleDecl {
            temporal,
            name,
            allow_baseline,
            baseline_limit,
            params,
            metamodels,
            summary: summary.ok_or_else(|| LangError::Parse {
                span: span.clone(),
                message: "rule is missing required 'summary'".to_string(),
            })?,
            docs: docs.ok_or_else(|| LangError::Parse {
                span: span.clone(),
                message: "rule is missing required 'docs'".to_string(),
            })?,
            invariant: invariant.ok_or_else(|| LangError::Parse {
                span: span.clone(),
                message: "rule is missing required 'invariant' block".to_string(),
            })?,
            span,
        })
    }

    pub(super) fn parse_opaque_rule(&mut self) -> Result<OpaqueRuleDecl> {
        let start = self.expect_kw("opaque")?;
        self.expect_kw("rule")?;
        let name = self.parse_qual_ident()?;
        self.expect_kw("on")?;
        let mut metamodels = vec![self.parse_qual_ident()?];
        while self.eat(&TokenKind::Comma) {
            metamodels.push(self.parse_qual_ident()?);
        }
        self.expect(&TokenKind::LBrace, "'{'")?;

        let mut summary = None;
        let mut allow_baseline = false;
        let mut reason = None;
        let mut docs = None;
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            if self.at_kw("allow") {
                self.parse_allow_baseline(&mut allow_baseline)?;
            } else if self.at_kw("summary") {
                let kw_span = self.advance().span;
                if summary.is_some() {
                    return Err(LangError::Parse {
                        span: kw_span,
                        message: "duplicate 'summary' in opaque rule".to_string(),
                    });
                }
                let (s, _) = self.expect_string()?;
                summary = Some(s);
            } else if self.at_kw("reason") {
                let kw_span = self.advance().span;
                if reason.is_some() {
                    return Err(LangError::Parse {
                        span: kw_span,
                        message: "duplicate 'reason' in opaque rule".to_string(),
                    });
                }
                let (r, _) = self.expect_string()?;
                reason = Some(r);
            } else if self.at_kw("docs") {
                let kw_span = self.advance().span;
                if docs.is_some() {
                    return Err(LangError::Parse {
                        span: kw_span,
                        message: "duplicate 'docs' in opaque rule".to_string(),
                    });
                }
                let (d, _) = self.expect_string()?;
                docs = Some(d);
            } else {
                return Err(self.error_here(
                    "expected 'allow baseline', 'summary', 'reason', or 'docs' inside opaque rule body".to_string(),
                ));
            }
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        let span = start.merge(&end);

        Ok(OpaqueRuleDecl {
            name,
            allow_baseline,
            metamodels,
            summary: summary.ok_or_else(|| LangError::Parse {
                span: span.clone(),
                message: "opaque rule is missing required 'summary'".to_string(),
            })?,
            reason: reason.ok_or_else(|| LangError::Parse {
                span: span.clone(),
                message: "opaque rule is missing required 'reason'".to_string(),
            })?,
            docs: docs.ok_or_else(|| LangError::Parse {
                span: span.clone(),
                message: "opaque rule is missing required 'docs'".to_string(),
            })?,
            span,
        })
    }

    fn parse_invariant_block(&mut self, prohibition: bool) -> Result<InvariantBlock> {
        let start = self.expect_kw("invariant")?;
        self.expect(&TokenKind::LBrace, "'{'")?;

        let mut vars = Vec::new();
        if self.eat_kw("for") {
            loop {
                vars.push(self.parse_var_decl()?);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
        }

        let when = if self.eat_kw("when") {
            Some(self.parse_expr()?)
        } else {
            None
        };

        let kind = if prohibition {
            if vars.is_empty() {
                return Err(self.error_here("a prohibition rule requires a 'for' domain".into()));
            }
            if !matches!(self.peek().kind, TokenKind::RBrace) {
                return Err(self.error_here("a prohibition rule ends after its 'for' domain and optional 'when' guard, without 'assert' or 'forbid'".into()));
            }
            InvariantKind::Prohibition
        } else if self.eat_kw("assert") {
            InvariantKind::Assert
        } else if self.eat_kw("forbid") {
            InvariantKind::Forbid
        } else {
            return Err(self.error_here("expected 'assert' or 'forbid'".to_string()));
        };

        let body = if prohibition {
            Expr {
                kind: ExprKind::Literal(Literal::Bool(true)),
                span: start.clone(),
            }
        } else {
            self.parse_expr()?
        };
        if kind == InvariantKind::Forbid
            && matches!(body.kind, ExprKind::Literal(Literal::Bool(true)))
        {
            return Err(LangError::Parse {
                span: body.span,
                message: "replace 'rule' with 'prohibition rule' and remove 'forbid true'".into(),
            });
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(InvariantBlock {
            vars,
            when,
            kind,
            body,
            span: start.merge(&end),
        })
    }
}
