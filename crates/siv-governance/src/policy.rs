use serde::{Deserialize, Serialize};
use siv_ir::Span;
use siv_ir::governance::{ApprovalsDecl, GovernanceDecl, Located, PartialPolicy};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

pub use siv_ir::governance::{ApprovalMode, ApproverGroup, Decision, Protection};

const REPOSITORY_WRITERS: &str = "repository.writers";

/// The complete policy namespace of one loaded verifier.
#[derive(Debug, Default)]
pub struct PolicyCatalog {
    pub rulesets: BTreeSet<String>,
    pub rules: BTreeMap<String, RuleCatalogEntry>,
}

#[derive(Debug, Clone, Default)]
pub struct RuleCatalogEntry {
    pub ruleset: Option<String>,
    pub strict_backends: BTreeSet<String>,
    pub has_declarative: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    BuiltIn,
    Project,
    Default,
    Ruleset(String),
    Rule(String),
    GovernanceChanges,
    EngineMinimum,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyOrigins {
    pub protection: Origin,
    pub exceptions: Origin,
    pub baselines: Origin,
    pub decision: Origin,
    pub mode: Origin,
    pub allow_self_approval: Origin,
    pub require_pr_approval: Origin,
    pub distinct_approvers: Origin,
    pub requirements: Origin,
}

impl Default for PolicyOrigins {
    fn default() -> Self {
        Self {
            protection: Origin::BuiltIn,
            exceptions: Origin::BuiltIn,
            baselines: Origin::BuiltIn,
            decision: Origin::BuiltIn,
            mode: Origin::BuiltIn,
            allow_self_approval: Origin::BuiltIn,
            require_pr_approval: Origin::BuiltIn,
            distinct_approvers: Origin::BuiltIn,
            requirements: Origin::BuiltIn,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Requirement {
    pub from: ApproverGroup,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveApprovals {
    pub mode: ApprovalMode,
    pub allow_self_approval: bool,
    pub require_pr_approval: bool,
    pub distinct_approvers: bool,
    pub requirements: Vec<Requirement>,
}

impl Default for EffectiveApprovals {
    fn default() -> Self {
        Self {
            mode: ApprovalMode::Explicit,
            allow_self_approval: true,
            require_pr_approval: false,
            distinct_approvers: true,
            requirements: vec![Requirement {
                from: ApproverGroup::RepositoryWriters,
                count: 1,
            }],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectivePolicy {
    pub protection: Protection,
    pub exceptions: Decision,
    pub baselines: Decision,
    pub approvals: EffectiveApprovals,
    pub origins: PolicyOrigins,
}

impl Default for EffectivePolicy {
    fn default() -> Self {
        Self {
            protection: Protection::Behavioral,
            exceptions: Decision::RequireApproval,
            baselines: Decision::RequireApproval,
            approvals: EffectiveApprovals::default(),
            origins: PolicyOrigins::default(),
        }
    }
}

/// All applicable approval conditions are embedded in the report so the authorization
/// process has no dependency on the source policy or project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestPolicy {
    pub decision: Decision,
    pub protection: Option<Protection>,
    pub mode: ApprovalMode,
    pub allow_self_approval: bool,
    pub require_pr_approval: bool,
    pub distinct_approvers: bool,
    pub requirements: Vec<Requirement>,
    pub origins: PolicyOrigins,
}

impl EffectivePolicy {
    pub fn request(&self, decision: Decision) -> RequestPolicy {
        RequestPolicy {
            decision,
            protection: Some(self.protection),
            mode: self.approvals.mode,
            allow_self_approval: self.approvals.allow_self_approval,
            require_pr_approval: self.approvals.require_pr_approval,
            distinct_approvers: self.approvals.distinct_approvers,
            requirements: self.approvals.requirements.clone(),
            origins: self.origins.clone(),
        }
    }

    pub fn exception_request(&self) -> RequestPolicy {
        let mut policy = self.request(self.exceptions);
        policy.protection = None;
        policy.origins.decision = policy.origins.exceptions.clone();
        policy
    }

    pub fn baseline_request(&self) -> RequestPolicy {
        let mut policy = self.request(self.baselines);
        policy.protection = None;
        policy.origins.decision = policy.origins.baselines.clone();
        policy
    }

    fn apply(
        &mut self,
        partial: &PartialPolicy,
        origin: Origin,
        groups: &BTreeMap<String, ApproverGroup>,
    ) -> Result<(), PolicyError> {
        apply(
            &mut self.protection,
            &mut self.origins.protection,
            &partial.protection,
            &origin,
        );
        apply(
            &mut self.exceptions,
            &mut self.origins.exceptions,
            &partial.exceptions,
            &origin,
        );
        apply(
            &mut self.baselines,
            &mut self.origins.baselines,
            &partial.baselines,
            &origin,
        );
        if let Some(approvals) = &partial.approvals {
            self.apply_approvals(approvals, &origin, groups)?;
        }
        Ok(())
    }

    fn apply_approvals(
        &mut self,
        partial: &ApprovalsDecl,
        origin: &Origin,
        groups: &BTreeMap<String, ApproverGroup>,
    ) -> Result<(), PolicyError> {
        apply(
            &mut self.approvals.mode,
            &mut self.origins.mode,
            &partial.mode,
            origin,
        );
        apply(
            &mut self.approvals.allow_self_approval,
            &mut self.origins.allow_self_approval,
            &partial.allow_self_approval,
            origin,
        );
        apply(
            &mut self.approvals.require_pr_approval,
            &mut self.origins.require_pr_approval,
            &partial.require_pr_approval,
            origin,
        );
        apply(
            &mut self.approvals.distinct_approvers,
            &mut self.origins.distinct_approvers,
            &partial.distinct_approvers,
            origin,
        );

        if !partial.requirements.is_empty() {
            let mut seen = BTreeSet::new();
            let mut requirements = Vec::new();
            for item in &partial.requirements {
                let group_name = &item.group.value;
                let from = groups.get(group_name).ok_or_else(|| {
                    PolicyError::new(
                        &item.group.span,
                        format!("unknown approver group '{group_name}'"),
                    )
                })?;
                if !seen.insert(from.clone()) {
                    return Err(PolicyError::new(
                        &item.group.span,
                        format!("duplicate approval requirement for '{group_name}'"),
                    ));
                }
                let maximum = match from {
                    ApproverGroup::GithubUser(_) => 1,
                    _ => u32::MAX,
                };
                if item.count == 0 || item.count > maximum {
                    return Err(PolicyError::new(
                        &item.span,
                        format!("impossible quorum of {} from '{group_name}'", item.count),
                    ));
                }
                requirements.push(Requirement {
                    from: from.clone(),
                    count: item.count,
                });
            }
            requirements.sort();
            self.approvals.requirements = requirements;
            self.origins.requirements = origin.clone();
        }
        Ok(())
    }

    fn enforce_minimum(&mut self, strict: bool) {
        if strict && self.protection < Protection::Strict {
            self.protection = Protection::Strict;
            self.origins.protection = Origin::EngineMinimum;
        }
    }
}

fn apply<T: Clone>(
    value: &mut T,
    source: &mut Origin,
    partial: &Option<Located<T>>,
    origin: &Origin,
) {
    if let Some(partial) = partial {
        *value = partial.value.clone();
        *source = origin.clone();
    }
}

#[derive(Debug, Error)]
#[error("{span}: {message}")]
pub struct PolicyError {
    pub span: Span,
    pub message: String,
}

impl PolicyError {
    fn new(span: &Span, message: impl Into<String>) -> Self {
        Self {
            span: span.clone(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Policy {
    default: EffectivePolicy,
    rulesets: BTreeMap<String, EffectivePolicy>,
    rules: BTreeMap<String, EffectivePolicy>,
    catalog: BTreeMap<String, RuleCatalogEntry>,
    governance_changes: RequestPolicy,
}

impl Policy {
    pub fn resolve(
        declaration: Option<&GovernanceDecl>,
        catalog: &PolicyCatalog,
    ) -> Result<Self, PolicyError> {
        let mut project = EffectivePolicy::default();
        let mut groups = BTreeMap::from([(
            REPOSITORY_WRITERS.to_owned(),
            ApproverGroup::RepositoryWriters,
        )]);
        let mut default = project.clone();
        let mut governance_changes = project.request(Decision::RequireApproval);
        let mut rulesets = BTreeMap::new();
        let mut rules = BTreeMap::new();

        if let Some(decl) = declaration {
            for (name, located) in &decl.approvers {
                groups.insert(name.clone(), normalize_group(located)?);
            }
            if let Some(approvals) = &decl.approvals {
                project.apply_approvals(approvals, &Origin::Project, &groups)?;
            }

            let mut governance = project.clone();
            let mut decision = Decision::RequireApproval;
            if let Some(changes) = &decl.governance_changes {
                if let Some(setting) = &changes.decision {
                    if setting.value == Decision::Allow {
                        return Err(PolicyError::new(
                            &setting.span,
                            "governance changes require at least one approval or must be denied",
                        ));
                    }
                    decision = setting.value;
                    governance.origins.decision = Origin::GovernanceChanges;
                }
                if let Some(approvals) = &changes.approvals {
                    governance.apply_approvals(approvals, &Origin::GovernanceChanges, &groups)?;
                }
            }
            governance_changes = governance.request(decision);

            default = project;
            if let Some(partial) = &decl.default {
                default.apply(partial, Origin::Default, &groups)?;
            }
            for (alias, partial) in &decl.rulesets {
                if !catalog.rulesets.contains(alias) {
                    return Err(PolicyError::new(
                        &partial.span,
                        format!("unknown ruleset dependency alias '{alias}'"),
                    ));
                }
                let mut policy = default.clone();
                policy.apply(&partial.value, Origin::Ruleset(alias.clone()), &groups)?;
                rulesets.insert(alias.clone(), policy);
            }
            for (rule, partial) in &decl.rules {
                let entry = catalog.rules.get(rule).ok_or_else(|| {
                    PolicyError::new(&partial.span, format!("unknown rule '{rule}'"))
                })?;
                if let Some(protection) = &partial.value.protection
                    && !entry.has_declarative
                    && !entry.strict_backends.is_empty()
                    && protection.value < Protection::Strict
                {
                    return Err(PolicyError::new(
                        &protection.span,
                        format!("rule '{rule}' requires strict protection"),
                    ));
                }
                let mut policy = entry
                    .ruleset
                    .as_ref()
                    .and_then(|alias| rulesets.get(alias))
                    .unwrap_or(&default)
                    .clone();
                policy.apply(&partial.value, Origin::Rule(rule.clone()), &groups)?;
                rules.insert(rule.clone(), policy);
            }
        }

        governance_changes.protection = None;
        Ok(Self {
            default,
            rulesets,
            rules,
            catalog: catalog.rules.clone(),
            governance_changes,
        })
    }

    pub fn default_policy(&self) -> &EffectivePolicy {
        &self.default
    }

    pub fn governance_changes(&self) -> RequestPolicy {
        self.governance_changes.clone()
    }

    pub fn rule(&self, rule: &str, backend: &str) -> Result<EffectivePolicy, PolicyError> {
        Ok(self.rule_with_minimum(rule, backend, false))
    }

    pub fn rule_with_minimum(&self, rule: &str, backend: &str, strict: bool) -> EffectivePolicy {
        self.rule_in_ruleset(rule, None, backend, strict)
    }

    /// When a rule is new, its candidate package alias can still select a protected ruleset policy.
    pub fn rule_in_ruleset(
        &self,
        rule: &str,
        candidate_ruleset: Option<&str>,
        backend: &str,
        strict: bool,
    ) -> EffectivePolicy {
        let entry = self.catalog.get(rule);
        let ruleset = match entry {
            Some(entry) => entry.ruleset.as_deref(),
            None => candidate_ruleset,
        };
        let mut policy = self
            .rules
            .get(rule)
            .or_else(|| ruleset.and_then(|alias| self.rulesets.get(alias)))
            .unwrap_or(&self.default)
            .clone();
        policy.enforce_minimum(
            strict || entry.is_some_and(|entry| entry.strict_backends.contains(backend)),
        );
        policy
    }
}

fn normalize_group(group: &Located<ApproverGroup>) -> Result<ApproverGroup, PolicyError> {
    let normalized = match &group.value {
        ApproverGroup::GithubUser(name) if valid_selector_part(name) => {
            ApproverGroup::GithubUser(name.to_ascii_lowercase())
        }
        ApproverGroup::GithubTeam(team)
            if team.split_once('/').is_some_and(|(org, slug)| {
                valid_selector_part(org) && valid_selector_part(slug)
            }) =>
        {
            ApproverGroup::GithubTeam(team.to_ascii_lowercase())
        }
        _ => {
            return Err(PolicyError::new(
                &group.span,
                "expected a GitHub login or an organization/team slug",
            ));
        }
    };
    Ok(normalized)
}

fn valid_selector_part(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}
