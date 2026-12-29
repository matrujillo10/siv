use super::Parser;
use crate::error::{LangError, Result};
use crate::lexer::TokenKind;
use siv_ir::Span;
use siv_ir::governance::*;
use std::collections::BTreeMap;

impl Parser {
    pub(super) fn parse_governance(&mut self) -> Result<GovernanceDecl> {
        let start = self.expect_kw("governance")?;
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut approvers = BTreeMap::new();
        let mut approvals = None;
        let mut governance_changes = None;
        let mut default = None;
        let mut rulesets = BTreeMap::new();
        let mut rules = BTreeMap::new();
        while self.peek().kind != TokenKind::RBrace {
            let (property, span) = self.expect_ident()?;
            match property.as_str() {
                "approvers" => {
                    let (name, group_span) = self.expect_ident()?;
                    self.expect(&TokenKind::LBrace, "'{'")?;
                    self.expect_kw("github")?;
                    self.expect(&TokenKind::Dot, "'.'")?;
                    let (kind, kind_span) = self.expect_ident()?;
                    let (selector, _) = self.expect_string()?;
                    let value = match kind.as_str() {
                        "team" => ApproverGroup::GithubTeam(selector),
                        "user" => ApproverGroup::GithubUser(selector),
                        _ => return Err(invalid(kind_span, "expected github.team or github.user")),
                    };
                    let end = self.expect(&TokenKind::RBrace, "'}'")?;
                    insert(&mut approvers, name, value, &group_span, &end)?;
                }
                "approvals" => assign(&mut approvals, self.parse_approvals()?, &property, span)?,
                "governance_changes" => {
                    let changes = self.parse_governance_changes(span.clone())?;
                    assign(&mut governance_changes, changes, &property, span)?;
                }
                "default" => assign(&mut default, self.parse_partial_policy()?, &property, span)?,
                "ruleset" | "rule" => {
                    let (name, selector_span) = self.parse_policy_selector(property == "rule")?;
                    let policy = self.parse_partial_policy()?;
                    let end = self.tokens[self.pos - 1].span.clone();
                    let policies = if property == "rule" {
                        &mut rules
                    } else {
                        &mut rulesets
                    };
                    insert(policies, name, policy, &selector_span, &end)?;
                }
                _ => {
                    return Err(invalid(
                        span,
                        format!("unknown governance property '{property}'"),
                    ));
                }
            }
        }

        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(GovernanceDecl {
            name,
            approvers,
            approvals,
            governance_changes,
            default,
            rulesets,
            rules,
            span: start.merge(&end),
        })
    }

    fn parse_policy_selector(&mut self, is_rule: bool) -> Result<(String, Span)> {
        if matches!(self.peek().kind, TokenKind::StringLit(_)) {
            let (name, span) = self.expect_string()?;
            if is_rule && self.eat(&TokenKind::Dot) {
                let rule = self.parse_qual_ident()?;
                let end = span.merge(&rule.span);
                return Ok((format!("{name}.{rule}"), end));
            }
            return Ok((name, span));
        }
        if is_rule {
            let name = self.parse_qual_ident()?;
            Ok((name.as_dotted(), name.span))
        } else {
            self.expect_ident()
        }
    }

    fn parse_governance_changes(&mut self, start: Span) -> Result<GovernanceChangesDecl> {
        if !self.eat(&TokenKind::LBrace) {
            let decision = self.parse_policy_decision()?;
            let span = start.merge(&decision.span);
            return Ok(GovernanceChangesDecl {
                decision: Some(decision),
                approvals: None,
                span,
            });
        }

        let mut decision = None;
        let mut approvals = None;
        while self.peek().kind != TokenKind::RBrace {
            let (property, span) = self.expect_ident()?;
            match property.as_str() {
                "decision" => assign(
                    &mut decision,
                    self.parse_policy_decision()?,
                    &property,
                    span,
                )?,
                "approvals" => assign(&mut approvals, self.parse_approvals()?, &property, span)?,
                _ => {
                    return Err(invalid(
                        span,
                        format!("unknown governance_changes property '{property}'"),
                    ));
                }
            }
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(GovernanceChangesDecl {
            decision,
            approvals,
            span: start.merge(&end),
        })
    }

    fn parse_partial_policy(&mut self) -> Result<PartialPolicy> {
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut policy = PartialPolicy::default();
        while self.peek().kind != TokenKind::RBrace {
            let (property, span) = self.expect_ident()?;
            match property.as_str() {
                "protection" => {
                    let (name, value_span) = self.expect_ident()?;
                    let value = match name.as_str() {
                        "observational" => Protection::Observational,
                        "behavioral" => Protection::Behavioral,
                        "strict" => Protection::Strict,
                        _ => {
                            return Err(invalid(
                                value_span,
                                format!("unknown protection level '{name}'"),
                            ));
                        }
                    };
                    assign(
                        &mut policy.protection,
                        Located {
                            value,
                            span: value_span,
                        },
                        &property,
                        span,
                    )?;
                }
                "exceptions" => assign(
                    &mut policy.exceptions,
                    self.parse_policy_decision()?,
                    &property,
                    span,
                )?,
                "baselines" => assign(
                    &mut policy.baselines,
                    self.parse_policy_decision()?,
                    &property,
                    span,
                )?,
                "approvals" => assign(
                    &mut policy.approvals,
                    self.parse_approvals()?,
                    &property,
                    span,
                )?,
                _ => {
                    return Err(invalid(
                        span,
                        format!("unknown policy property '{property}'"),
                    ));
                }
            }
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(policy)
    }

    fn parse_policy_decision(&mut self) -> Result<Located<Decision>> {
        let (name, mut span) = self.expect_ident()?;
        let value = match name.as_str() {
            "allow" => Decision::Allow,
            "deny" => Decision::Deny,
            "require" => {
                span = span.merge(&self.expect_kw("approval")?);
                Decision::RequireApproval
            }
            _ => {
                return Err(invalid(
                    span,
                    "expected 'allow', 'deny' or 'require approval'",
                ));
            }
        };
        Ok(Located { value, span })
    }

    fn parse_approvals(&mut self) -> Result<ApprovalsDecl> {
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut approvals = ApprovalsDecl::default();
        while self.peek().kind != TokenKind::RBrace {
            let (property, span) = self.expect_ident()?;
            match property.as_str() {
                "mode" => {
                    let (name, value_span) = self.expect_ident()?;
                    let value = match name.as_str() {
                        "explicit" => ApprovalMode::Explicit,
                        "implicit" => ApprovalMode::Implicit,
                        _ => return Err(invalid(value_span, "expected 'explicit' or 'implicit'")),
                    };
                    assign(
                        &mut approvals.mode,
                        Located {
                            value,
                            span: value_span,
                        },
                        &property,
                        span,
                    )?;
                }
                "allow_self_approval" => assign(
                    &mut approvals.allow_self_approval,
                    self.parse_policy_bool()?,
                    &property,
                    span,
                )?,
                "require_pr_approval" => assign(
                    &mut approvals.require_pr_approval,
                    self.parse_policy_bool()?,
                    &property,
                    span,
                )?,
                "distinct_approvers" => assign(
                    &mut approvals.distinct_approvers,
                    self.parse_policy_bool()?,
                    &property,
                    span,
                )?,
                "require" => {
                    let token = self.advance();
                    let TokenKind::IntLit(raw_count) = token.kind else {
                        return Err(invalid(token.span, "expected a positive approval count"));
                    };
                    let count = u32::try_from(raw_count)
                        .ok()
                        .filter(|count| *count > 0)
                        .ok_or_else(|| invalid(token.span, "expected a positive approval count"))?;
                    self.expect_kw("from")?;
                    let group = self.parse_qual_ident()?;
                    let group_name = group.as_dotted();
                    approvals.requirements.push(RequirementDecl {
                        count,
                        span: span.merge(&group.span),
                        group: Located {
                            value: group_name,
                            span: group.span,
                        },
                    });
                }
                _ => {
                    return Err(invalid(
                        span,
                        format!("unknown approval property '{property}'"),
                    ));
                }
            }
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(approvals)
    }

    fn parse_policy_bool(&mut self) -> Result<Located<bool>> {
        let (name, span) = self.expect_ident()?;
        let value = match name.as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(invalid(span, "expected boolean 'true' or 'false'")),
        };
        Ok(Located { value, span })
    }
}

fn invalid(span: Span, message: impl Into<String>) -> LangError {
    LangError::Parse {
        span,
        message: message.into(),
    }
}

fn assign<T>(field: &mut Option<T>, value: T, property: &str, span: Span) -> Result<()> {
    if field.replace(value).is_some() {
        return Err(invalid(span, format!("duplicate '{property}' property")));
    }
    Ok(())
}

fn insert<T>(
    declarations: &mut BTreeMap<String, Located<T>>,
    name: String,
    value: T,
    start: &Span,
    end: &Span,
) -> Result<()> {
    if declarations.contains_key(&name) {
        return Err(invalid(
            start.clone(),
            format!("duplicate declaration for '{name}'"),
        ));
    }
    declarations.insert(
        name,
        Located {
            value,
            span: start.merge(end),
        },
    );
    Ok(())
}
