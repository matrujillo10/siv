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

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleProfile {
    pub rule: String,
    /// Reused raw evidence for every backend of this rule. Policies are still applied for this run.
    #[serde(default)]
    pub cache_hit: bool,
    /// Reason for the raw verification reuse decision, independent of current policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_reason: Option<String>,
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
