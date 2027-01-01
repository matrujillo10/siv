//! Optional wall-clock observations for an ordinary run. Timings never decide a verdict.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunProfile {
    pub total_ms: f64,
    pub stages: BTreeMap<String, f64>,
    /// Non-overlapping parts of the binding stage, in milliseconds.
    #[serde(default)]
    pub binding_ms: BTreeMap<String, f64>,
    /// A local hit reuses a completed consistency proof and runs no solver queries.
    #[serde(default)]
    pub l1_cache_hit: bool,
    /// Previously validated evidence covered every required rule.
    #[serde(default)]
    pub projection_skipped: bool,
    /// Wall time counted by both extraction and solver stages, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l1_overlap_ms: Option<f64>,
    /// Incremental L1 probes in execution order, omitted on a cache hit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub solver_queries: Vec<SolverQueryProfile>,
    pub extractors: Vec<ExtractorProfile>,
    pub rules: Vec<RuleProfile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractorProfile {
    pub name: String,
    pub elapsed_ms: f64,
    pub files: usize,
    /// Legacy counter, always zero since all input fingerprints use file bytes.
    #[serde(default)]
    pub git_fingerprints: usize,
    /// Environment inputs keyed by name. False marks an unset pass_env name.
    #[serde(default)]
    pub cache_env: BTreeMap<String, bool>,
    pub cache_hits: usize,
    pub scopes_extracted: usize,
    pub scopes_removed: usize,
    /// Fraction in [0,1]. No active scopes means no hit rate.
    pub hit_rate: Option<f64>,
    pub entities: usize,
    pub relations: usize,
    pub entities_written: usize,
    pub relations_written: usize,
}

/// One observed reason for a rule's raw evidence reuse decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheReason {
    Reused,
    Disabled,
    Invalidated,
    NoValidEntry,
    KeyChanged,
    ExplanationUnavailable,
    BackendNotCacheable,
    Unavailable,
    ProjectionInvalid,
    NotEvaluated,
    /// A newer producer reported a reason this reader does not recognize.
    #[serde(other)]
    Unknown,
}

impl std::fmt::Display for CacheReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Reused => "reused",
            Self::Disabled => "disabled",
            Self::Invalidated => "invalidated",
            Self::NoValidEntry => "no_valid_entry",
            Self::KeyChanged => "key_changed",
            Self::ExplanationUnavailable => "explanation_unavailable",
            Self::BackendNotCacheable => "backend_not_cacheable",
            Self::Unavailable => "unavailable",
            Self::ProjectionInvalid => "projection_invalid",
            Self::NotEvaluated => "not_evaluated",
            Self::Unknown => "unknown",
        })
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleProfile {
    pub rule: String,
    /// Reused raw evidence for every backend of this rule. Policies are still applied for this run.
    #[serde(default)]
    pub cache_hit: bool,
    /// Reason for the raw verification reuse decision, independent of current policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_reason: Option<CacheReason>,
    pub elapsed_ms: f64,
    pub subjects: Option<usize>,
    #[serde(default)]
    pub coverage_kind: crate::verdict::CoverageKind,
    pub findings: usize,
    /// Breakdown within the declarative backend. Omitted if it did not run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sql_ms: BTreeMap<String, f64>,
    pub backends: Vec<BackendProfile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolverQueryProfile {
    pub kind: String,
    pub subject: String,
    pub result: String,
    pub elapsed_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackendProfile {
    pub backend_id: String,
    pub elapsed_ms: f64,
}

#[cfg(test)]
mod tests {
    use super::{CacheReason, RuleProfile};

    #[test]
    fn cache_reasons_keep_their_json_and_cli_names() {
        for (reason, label) in [
            (CacheReason::Reused, "reused"),
            (CacheReason::Disabled, "disabled"),
            (CacheReason::Invalidated, "invalidated"),
            (CacheReason::NoValidEntry, "no_valid_entry"),
            (CacheReason::KeyChanged, "key_changed"),
            (
                CacheReason::ExplanationUnavailable,
                "explanation_unavailable",
            ),
            (CacheReason::BackendNotCacheable, "backend_not_cacheable"),
            (CacheReason::Unavailable, "unavailable"),
            (CacheReason::ProjectionInvalid, "projection_invalid"),
            (CacheReason::NotEvaluated, "not_evaluated"),
            (CacheReason::Unknown, "unknown"),
        ] {
            let profile = RuleProfile {
                cache_reason: Some(reason),
                ..RuleProfile::default()
            };
            let json = serde_json::to_value(&profile).unwrap();
            assert_eq!(json["cache_reason"], label);
            assert_eq!(reason.to_string(), label);
            assert_eq!(
                serde_json::from_value::<RuleProfile>(json).unwrap(),
                profile
            );
        }
    }

    #[test]
    fn missing_and_future_cache_reasons_remain_distinct() {
        let mut json = serde_json::to_value(RuleProfile::default()).unwrap();
        assert!(json.get("cache_reason").is_none());
        let legacy: RuleProfile = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(legacy.cache_reason, None);

        json["cache_reason"] = "future_reason".into();
        let future: RuleProfile = serde_json::from_value(json).unwrap();
        assert_eq!(future.cache_reason, Some(CacheReason::Unknown));
    }
}
