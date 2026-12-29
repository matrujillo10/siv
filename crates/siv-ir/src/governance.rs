use crate::Span;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Optional policy properties carry their own source location for resolution diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Located<T> {
    pub value: T,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Decision {
    Allow,
    RequireApproval,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protection {
    Observational,
    Behavioral,
    Strict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    Explicit,
    Implicit,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApproverGroup {
    RepositoryWriters,
    GithubTeam(String),
    GithubUser(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementDecl {
    pub count: u32,
    pub group: Located<String>,
    pub span: Span,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalsDecl {
    pub mode: Option<Located<ApprovalMode>>,
    pub allow_self_approval: Option<Located<bool>>,
    pub require_pr_approval: Option<Located<bool>>,
    pub distinct_approvers: Option<Located<bool>>,
    pub requirements: Vec<RequirementDecl>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialPolicy {
    pub protection: Option<Located<Protection>>,
    pub exceptions: Option<Located<Decision>>,
    pub baselines: Option<Located<Decision>>,
    pub approvals: Option<ApprovalsDecl>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GovernanceChangesDecl {
    pub decision: Option<Located<Decision>>,
    pub approvals: Option<ApprovalsDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GovernanceDecl {
    pub name: String,
    pub approvers: BTreeMap<String, Located<ApproverGroup>>,
    pub approvals: Option<ApprovalsDecl>,
    pub governance_changes: Option<GovernanceChangesDecl>,
    pub default: Option<PartialPolicy>,
    pub rulesets: BTreeMap<String, Located<PartialPolicy>>,
    pub rules: BTreeMap<String, Located<PartialPolicy>>,
    pub span: Span,
}
