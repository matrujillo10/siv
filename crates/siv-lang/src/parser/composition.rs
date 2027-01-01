use super::Parser;
use crate::error::{LangError, Result};
use crate::lexer::TokenKind;
use siv_ir::ast::*;

impl Parser {
    // --- Ruleset ---

    pub(super) fn parse_ruleset(&mut self) -> Result<RulesetDecl> {
        let start = self.expect_kw("ruleset")?;
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut uses = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            let ustart = self.expect_kw("use")?;
            let rule = self.parse_qual_ident()?;
            let mut uend = rule.span.clone();
            let mut args = Vec::new();
            if self.eat(&TokenKind::LParen) {
                while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
                    let (k, kspan) = self.expect_ident()?;
                    self.expect(&TokenKind::Colon, "':'")?;
                    let (v, vspan) = self.parse_literal()?;
                    args.push((k, v, kspan.merge(&vspan)));
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                uend = self.expect(&TokenKind::RParen, "')'")?;
            }
            uses.push(UseItem {
                rule,
                args,
                span: ustart.merge(&uend),
            });
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(RulesetDecl {
            name,
            uses,
            span: start.merge(&end),
        })
    }

    // --- Binder ---

    pub(super) fn parse_binder(&mut self) -> Result<BinderDecl> {
        let start = self.expect_kw("binder")?;
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut items = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            items.push(self.parse_binder_item()?);
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(BinderDecl {
            name,
            items,
            span: start.merge(&end),
        })
    }

    fn parse_binder_item(&mut self) -> Result<BinderItem> {
        if self.at_kw("import") {
            let istart = self.advance().span;
            let is_preset = self.eat_kw("preset");
            let (target, iend) = self.expect_string()?;
            Ok(BinderItem::Import(ImportItem {
                is_preset,
                target,
                span: istart.merge(&iend),
            }))
        } else if self.at_kw("override") {
            self.parse_binder_override()
        } else if self.at_kw("bind") {
            self.parse_binder_bind()
        } else if self.at_kw("unclassified") {
            self.parse_binder_unclassified()
        } else {
            Err(self.error_here(
                "expected 'import', 'override', 'bind', or 'unclassified' inside binder"
                    .to_string(),
            ))
        }
    }

    fn parse_binder_override(&mut self) -> Result<BinderItem> {
        let ostart = self.advance().span;
        let target = self.parse_qual_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        self.expect_kw("exclude")?;
        self.expect_kw("where")?;
        let exclude_where = self.parse_expr()?;
        self.expect_kw("because")?;
        let (because, _) = self.expect_string()?;
        let oend = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(BinderItem::Override(OverrideItem {
            target,
            exclude_where,
            because,
            span: ostart.merge(&oend),
        }))
    }

    fn parse_binding_source(&mut self, parts: usize) -> Result<QualIdent> {
        if !matches!(self.peek().kind, TokenKind::StringLit(_)) {
            return self.parse_qual_ident();
        }
        let (alias, span) = self.expect_string()?;
        self.expect(&TokenKind::Dot, "'.'")?;
        let mut source = self.parse_qual_ident()?;
        if alias.is_empty() || source.parts.len() != parts {
            return Err(LangError::Parse {
                span,
                message: "a producer qualifier requires a nonempty alias followed by the canonical source name".into(),
            });
        }
        source.parts.insert(0, alias);
        source.span = span.merge(&source.span);
        Ok(source)
    }

    fn parse_binder_bind(&mut self) -> Result<BinderItem> {
        let bstart = self.advance().span;
        if self.at_kw("relation") && !matches!(self.peek_at(1).kind, TokenKind::Colon) {
            self.advance(); // 'relation'
            let source_relation = self.parse_binding_source(3)?;
            self.expect_kw("as")?;
            let mut targets = vec![self.parse_qual_ident()?];
            while self.eat(&TokenKind::Comma) {
                targets.push(self.parse_qual_ident()?);
            }
            let bend = targets.last().unwrap().span.clone();
            return Ok(BinderItem::BindRelation(BindRelationItem {
                source_relation,
                targets,
                span: bstart.merge(&bend),
            }));
        }

        // Optional label: `bind label: qual_ident ...`
        let label = if matches!(self.peek().kind, TokenKind::Ident(_))
            && self.peek_at(1).kind == TokenKind::Colon
        {
            let (lbl, _) = self.expect_ident()?;
            self.advance(); // ':'
            Some(lbl)
        } else {
            None
        };
        let source_type = self.parse_binding_source(2)?;
        let filter = if self.eat_kw("where") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.expect_kw("as")?;
        let mut targets = vec![self.parse_qual_ident()?];
        while self.eat(&TokenKind::Comma) {
            targets.push(self.parse_qual_ident()?);
        }
        let bend = targets.last().unwrap().span.clone();
        Ok(BinderItem::Bind(BindItem {
            label,
            source_type,
            filter,
            targets,
            span: bstart.merge(&bend),
        }))
    }

    fn parse_binder_unclassified(&mut self) -> Result<BinderItem> {
        let ustart = self.advance().span;
        let source_type = self.parse_binding_source(2)?;
        self.expect(&TokenKind::FatArrow, "'=>'")?;
        let (pol_str, pend) = self.expect_ident()?;
        let policy = match pol_str.as_str() {
            "fail" => UnclassifiedPolicy::Fail,
            "warn" => UnclassifiedPolicy::Warn,
            "allow" => UnclassifiedPolicy::Allow,
            other => {
                return Err(LangError::Parse {
                    span: pend,
                    message: format!(
                        "expected 'fail', 'warn', or 'allow' after '=>', found '{other}'"
                    ),
                });
            }
        };
        Ok(BinderItem::Unclassified(UnclassifiedItem {
            source_type,
            policy,
            span: ustart.merge(&pend),
        }))
    }

    // --- Exceptions ---

    pub(super) fn parse_exceptions(&mut self) -> Result<ExceptionsDecl> {
        let start = self.expect_kw("exceptions")?;
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut items = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            let estart = self.expect_kw("except")?;
            let first = self.parse_qual_ident()?;
            let (label, rule) = if self.eat_kw("on") {
                if first.parts.len() != 1 {
                    return Err(
                        self.error_here("exception name must be a single identifier".into())
                    );
                }
                let label = first.as_dotted();
                if items
                    .iter()
                    .any(|i: &ExceptItem| i.name.as_ref() == Some(&label))
                {
                    return Err(self.error_here(format!("duplicate exception '{label}'")));
                }
                (Some(label), self.parse_qual_ident()?)
            } else {
                (None, first)
            };
            let (fingerprint, source_type, source_filter, when) = if self.eat_kw("fingerprint") {
                let (fp, _) = self.expect_string()?;
                if label.is_none()
                    || !fp
                        .strip_prefix("sha256:")
                        .is_some_and(|h| h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit()))
                {
                    return Err(self.error_here(
                        "expected a named exception with a full sha256 fingerprint".into(),
                    ));
                }
                (
                    Some(fp.to_ascii_lowercase()),
                    QualIdent {
                        parts: vec![],
                        span: estart.clone(),
                    },
                    None,
                    None,
                )
            } else {
                self.expect_kw("for")?;
                let ty = self.parse_qual_ident()?;
                let filter = if self.eat_kw("where") {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                let guard = if self.eat_kw("when") {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                (None, ty, filter, guard)
            };
            self.expect_kw("because")?;
            let (because, mut eend) = self.expect_string()?;
            let mut metadata = std::collections::BTreeMap::new();
            if self.eat_kw("metadata") {
                self.expect(&TokenKind::LBrace, "'{'")?;
                while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                    let (k, _) = self.expect_ident()?;
                    self.expect(&TokenKind::Eq, "'='")?;
                    let (v, _) = self.expect_string()?;
                    if metadata.insert(k.clone(), v).is_some() {
                        return Err(self.error_here(format!("duplicate metadata key '{k}'")));
                    }
                }
                eend = self.expect(&TokenKind::RBrace, "'}'")?;
            }
            let mut comments = Vec::new();
            while self.eat_kw("comment") {
                let (date, _) = self.expect_string()?;
                self.expect_kw("by")?;
                let (author, _) = self.expect_string()?;
                let (text, end) = self.expect_string()?;
                eend = end;
                comments.push(ExceptionComment { date, author, text });
            }
            items.push(ExceptItem {
                name: label,
                fingerprint,
                metadata,
                comments,
                rule,
                source_type,
                source_filter,
                when,
                because,
                span: estart.merge(&eend),
            });
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(ExceptionsDecl {
            name,
            items,
            span: start.merge(&end),
        })
    }

    // --- L2 Test Scenario ---

    pub(super) fn parse_scenario(&mut self) -> Result<ScenarioDecl> {
        let start = self.expect_kw("scenario")?;
        let (name, _) = self.expect_ident()?;
        self.expect_kw("on")?;
        let mut metamodels = vec![self.parse_qual_ident()?];
        while self.eat(&TokenKind::Comma) {
            metamodels.push(self.parse_qual_ident()?);
        }
        self.expect_kw("expect")?;
        let expect = if self.eat(&TokenKind::LBrace) {
            let mut rules = Vec::new();
            let mut names = std::collections::BTreeSet::new();
            loop {
                let rule = self.parse_qual_ident()?;
                if !names.insert(rule.as_dotted()) {
                    return Err(LangError::Parse {
                        message: format!("duplicate expectation for rule '{rule}'"),
                        span: rule.span,
                    });
                }
                self.expect(&TokenKind::Colon, "':'")?;
                rules.push((rule, self.parse_expected_status()?));
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RBrace, "'}'")?;
            ScenarioExpect::Rules(rules)
        } else {
            match self.parse_expected_status()? {
                ExpectedStatus::Pass => ScenarioExpect::Pass,
                ExpectedStatus::Fail => ScenarioExpect::Fail,
            }
        };
        self.expect(&TokenKind::LBrace, "'{'")?;
        let (items, temporal) = if self.at_kw("previous")
            && self.peek_at(1).kind == TokenKind::LBrace
        {
            self.advance();
            self.advance();
            let previous = self.scenario_items()?;
            self.expect(&TokenKind::RBrace, "'}'")?;
            self.expect_kw("current")?;
            self.expect(&TokenKind::LBrace, "'{'")?;
            let items = self.scenario_items()?;
            self.expect(&TokenKind::RBrace, "'}'")?;
            let mut pairs = Vec::new();
            while self.at_kw("pair") {
                let start = self.advance().span;
                let (current, _) = self.expect_ident()?;
                self.expect_kw("with")?;
                let (previous, _) = self.expect_ident()?;
                self.expect_kw("modified")?;
                let (flag, end) = self.expect_ident()?;
                let modified = match flag.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(LangError::Parse {
                            span: end,
                            message: "pair requires an explicit modified true or modified false"
                                .into(),
                        });
                    }
                };
                pairs.push(ScenarioPair {
                    current,
                    previous,
                    modified,
                    span: start.merge(&end),
                });
            }
            (items, Some(ScenarioHistory { previous, pairs }))
        } else {
            (self.scenario_items()?, None)
        };
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(ScenarioDecl {
            name,
            metamodels,
            expect,
            items,
            temporal,
            span: start.merge(&end),
        })
    }

    fn scenario_items(&mut self) -> Result<Vec<ScenarioItem>> {
        let mut items = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            items.push(self.parse_scenario_item()?);
        }
        Ok(items)
    }

    fn parse_expected_status(&mut self) -> Result<ExpectedStatus> {
        let (word, span) = self.expect_ident()?;
        match word.as_str() {
            "pass" => Ok(ExpectedStatus::Pass),
            "fail" => Ok(ExpectedStatus::Fail),
            other => Err(LangError::Parse {
                span,
                message: format!("expected 'pass' or 'fail', found '{other}'"),
            }),
        }
    }

    fn parse_scenario_item(&mut self) -> Result<ScenarioItem> {
        let first = self.parse_qual_ident()?;
        if self.peek().kind == TokenKind::LParen {
            if first.parts.len() != 2 {
                return Err(LangError::Parse {
                    span: first.span,
                    message: "relation fact in scenario must have form 'inst.rel(arg1, ...)'"
                        .to_string(),
                });
            }
            self.advance(); // '('
            let mut args = Vec::new();
            while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
                let (a, _) = self.expect_ident()?;
                args.push(a);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let rend = self.expect(&TokenKind::RParen, "')'")?;
            let mut parts = first.parts;
            let relation = parts.pop().unwrap();
            let receiver = parts.pop().unwrap();
            return Ok(ScenarioItem::RelFact(RelFact {
                receiver,
                relation,
                args,
                span: first.span.merge(&rend),
            }));
        }

        let (inst_name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut fields = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            let (k, kspan) = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "':'")?;
            let (v, vspan) = self.parse_literal()?;
            fields.push((k, v, kspan.merge(&vspan)));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let iend = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(ScenarioItem::Instance(InstanceDecl {
            ty: first.clone(),
            name: inst_name,
            fields,
            span: first.span.merge(&iend),
        }))
    }
}
