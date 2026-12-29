use crate::policy::{ApproverGroup, Decision, RequestPolicy};
use crate::report::RevisionContext;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// A scope is a single rule/backend/operation or an explicitly project-wide operation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Scope {
    pub rule: Option<String>,
    pub backend: Option<String>,
    pub operation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub fingerprint: String,
    #[serde(flatten)]
    pub scope: Scope,
    pub policy: RequestPolicy,
    pub change: Value,
    pub evidence: Value,
    pub evidence_fingerprint: String,
}

impl Request {
    pub fn new(
        context: &RevisionContext,
        scope: Scope,
        policy: RequestPolicy,
        change: Value,
        evidence: Value,
    ) -> Self {
        let fingerprint = request_digest(context, &scope, &policy, &change, &evidence);
        let id = format!("GOV-{fingerprint}");
        let evidence_fingerprint = digest("siv-governance-evidence-v1", &evidence);
        Self {
            id,
            fingerprint,
            scope,
            policy,
            change,
            evidence,
            evidence_fingerprint,
        }
    }

    pub(crate) fn validate(&self, context: &RevisionContext) -> Result<(), String> {
        let expected = request_digest(
            context,
            &self.scope,
            &self.policy,
            &self.change,
            &self.evidence,
        );
        if self.fingerprint != expected
            || self.id != format!("GOV-{expected}")
            || self.evidence_fingerprint != digest("siv-governance-evidence-v1", &self.evidence)
        {
            return Err(format!(
                "governance request '{}' has an inconsistent fingerprint",
                self.id
            ));
        }
        if self.scope.operation.is_empty()
            || self.scope.rule.as_deref() == Some("")
            || self.scope.backend.as_deref() == Some("")
            || self.scope.rule.is_none() && self.scope.backend.is_some()
        {
            return Err(format!(
                "governance request '{}' has an invalid scope",
                self.id
            ));
        }
        if self.scope.operation == "governance_changes" && self.policy.decision == Decision::Allow {
            return Err(format!(
                "governance request '{}' cannot automatically allow a policy change",
                self.id
            ));
        }
        let mut unique = BTreeSet::new();
        for requirement in &self.policy.requirements {
            if requirement.count == 0
                || !unique.insert(&requirement.from)
                || matches!(requirement.from, ApproverGroup::GithubUser(_))
                    && requirement.count != 1
            {
                return Err(format!(
                    "governance request '{}' has an invalid quorum",
                    self.id
                ));
            }
        }
        Ok(())
    }
}

fn request_digest(
    context: &RevisionContext,
    scope: &Scope,
    policy: &RequestPolicy,
    change: &Value,
    relevant_evidence: &Value,
) -> String {
    let mut requirements = policy.requirements.clone();
    requirements.sort();
    let policy_value = json!({
        "decision": policy.decision,
        "protection": policy.protection,
        "mode": policy.mode,
        "allow_self_approval": policy.allow_self_approval,
        "require_pr_approval": policy.require_pr_approval,
        "distinct_approvers": policy.distinct_approvers,
        "requirements": requirements,
    });
    digest(
        "siv-governance-request-v1",
        &json!({
            "repository": context.repository.as_ref().map(|repository| repository.to_ascii_lowercase()),
            "pr": context.pr,
            "scope": scope,
            "change": change,
            "evidence": relevant_evidence,
            "policy": policy_value,
        }),
    )
}

fn digest(domain: &str, value: &Value) -> String {
    let mut hash = Sha256::new();
    hash.update(domain.as_bytes());
    hash.update([0]);
    hash.update(canonical_json(value).to_string().as_bytes());
    format!("{:x}", hash.finalize())
}

fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Object(entries) => entries
            .iter()
            .map(|(key, value)| (key.clone(), canonical_json(value)))
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect(),
        Value::Array(entries) => Value::Array(entries.iter().map(canonical_json).collect()),
        other => other.clone(),
    }
}
