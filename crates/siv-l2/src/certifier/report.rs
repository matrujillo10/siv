//! Public report types of L2 certification (`L2Report`, `ExtractorL2Report`, ...) and the
//! small-scope / sampling constants that bound a run.

use crate::error::Result;
use serde::{Deserialize, Serialize};
use siv_ir::verdict::{CoverageKind, L2Tier, Regime, VerdictStatus};
use siv_runner::{CertificationArtifact, CertificationInputs};

/// Maximum number of discrepancy samples reported per class (Back-end discrepancies, and
/// separately SMT/SQL semantics mismatches). Counters keep counting past the cap.
pub const MAX_DISCREPANCY_SAMPLES: usize = 10;

/// Differential worlds are synthesized for every solver scope `k` in
/// `MIN_DIFF_SCOPE..=min(MAX_DIFF_SCOPE, solver scope)` (ADR-007: small-scope `k = 2..5`).
pub const MIN_DIFF_SCOPE: usize = 2;
pub const MAX_DIFF_SCOPE: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum DiscrepancyKind {
    Fp,
    Fn,
    Error,
    /// The two halves of the declarative oracle disagree (the Z3 encoding says a synthesized
    /// world is a model / counter-model of the rule, the SQL evaluation says otherwise). This is
    /// an internal `siv` error: it fails certification and is never attributed to the Back-end.
    #[serde(rename = "SEMANTICS_MISMATCH")]
    SemanticsMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscrepancySample {
    pub source: String,
    pub kind: DiscrepancyKind,
    pub frontend_status: VerdictStatus,
    pub backend_status: VerdictStatus,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioOutcome {
    pub name: String,
    /// Retained in the report for existing readers. New suites always use `scenarios`.
    pub bucket: String,
    pub expected: String,
    /// Explicit author expectations. Unlisted failures block without earning test credit.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub expected_rules: std::collections::BTreeMap<String, VerdictStatus>,
    pub actual: VerdictStatus,
    pub passed: bool,
    /// Actual executions, independent of the author’s expectations.
    #[serde(default)]
    pub observations: Vec<ScenarioObservation>,
}

/// Test feedback cannot be persisted as a certificate or used to revoke one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleTestReport {
    pub package: String,
    pub rule: Option<String>,
    pub scenarios: Vec<ScenarioOutcome>,
    pub warnings: Vec<String>,
    pub missing_expectations: Vec<String>,
    pub opaque_without_backend: Vec<String>,
    pub backends: Vec<BackendTestSummary>,
    pub passed: bool,
}

/// Scenario checks only. A test cannot claim a tier or an artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendTestSummary {
    pub backend_id: String,
    pub rule: String,
    pub scenarios_run: usize,
    pub scenarios_failed: usize,
    pub scenarios_skipped: usize,
    pub technical_errors: usize,
    pub discrepancies: Vec<DiscrepancySample>,
    pub passed: bool,
}

impl From<BackendL2Summary> for BackendTestSummary {
    fn from(check: BackendL2Summary) -> Self {
        Self {
            backend_id: check.backend_id,
            rule: check.rule,
            scenarios_run: check.scenarios_run,
            scenarios_failed: check.scenarios_failed,
            scenarios_skipped: check.scenarios_skipped,
            technical_errors: check.technical_errors,
            discrepancies: check.discrepancies,
            passed: check.certified,
        }
    }
}

/// Measurements from a single rule evaluation on a hand-authored scenario.
/// Observations never substitute for independently authored expectations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioObservation {
    pub rule: String,
    pub backend_id: String,
    pub status: VerdictStatus,
    pub entities_evaluated: Option<usize>,
    pub coverage_kind: CoverageKind,
    pub findings: usize,
}

impl From<&siv_ir::verdict::BackendVerdict> for ScenarioObservation {
    fn from(v: &siv_ir::verdict::BackendVerdict) -> Self {
        Self {
            rule: v.rule.clone(),
            backend_id: v.backend_id.clone(),
            status: v.status,
            entities_evaluated: v.entities_evaluated,
            coverage_kind: v.coverage_kind,
            findings: v.findings.len(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendL2Summary {
    pub backend_id: String,
    pub rule: String,
    pub regime: Regime,
    pub tier: L2Tier,
    /// Scenario comparisons counted for this Back-end, including technical failures.
    pub scenarios_run: usize,
    pub scenarios_failed: usize,
    /// Scenarios executed without a per-rule expectation that earned no credit.
    /// Technical errors count as failed comparisons instead.
    #[serde(default)]
    pub scenarios_skipped: usize,
    /// Legacy external comparison count. Current packages always report zero.
    pub differential_worlds_tested: usize,
    /// Z3 positive worlds confirmed by the SQL oracle.
    #[serde(default)]
    pub positive_worlds_tested: usize,
    /// Meaning of the SQL coverage count on positive worlds. Absent without such a world.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positive_worlds_coverage_kind: Option<CoverageKind>,
    /// Positive worlds with a nonempty SQL subject or witness count. For a global
    /// expression this stays zero because a subject count is inapplicable.
    #[serde(default)]
    pub positive_worlds_exercising_guard: usize,
    #[serde(default)]
    pub negative_worlds_tested: usize,
    pub false_positives: usize,
    pub false_negatives: usize,
    pub technical_errors: usize,
    /// SMT/SQL disagreements on a synthesized world (internal `siv` error, not a Back-end bug).
    #[serde(default)]
    pub semantics_mismatches: usize,
    pub discrepancies: Vec<DiscrepancySample>,
    pub certified: bool,
    /// Key (`.siv/cache/l2/<key>.json`) of the certification artifact this run entitles the
    /// Back-end to. `None` unless the whole package certified, this Back-end certified, and it
    /// matched the required scenario evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_key: Option<String>,
    /// What the artifact key is bound to (custom Back-ends whose rule exists in the package).
    /// Used by `siv certify` to write the artifact, or revoke a stale one when certification fails.
    #[serde(skip)]
    pub certification: Option<CertificationInputs>,
}

impl BackendL2Summary {
    /// Artifact to persist for this Back-end, if this run entitles it to one.
    pub fn artifact(&self) -> Result<Option<CertificationArtifact>> {
        match (&self.artifact_key, &self.certification) {
            (Some(_), Some(inputs)) => {
                Ok(Some(CertificationArtifact::new(inputs.clone(), self.tier)?))
            }
            _ => Ok(None),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L2Report {
    pub package: String,
    pub l0_passed: bool,
    /// No L0 solver query is needed for a purely opaque package.
    #[serde(default)]
    pub l0_scope: Option<usize>,
    pub l0_messages: Vec<String>,
    /// Non-blocking diagnostics, separate from consistency and certification evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Opaque rules with no executable backend cannot earn L2.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opaque_without_backend: Vec<String>,
    /// Shared suites require meaningful passing and failing evidence for every rule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_expectations: Vec<String>,
    pub scenarios: Vec<ScenarioOutcome>,
    pub backends: Vec<BackendL2Summary>,
    pub certified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractorFixtureSummary {
    pub size: String,
    pub passed: bool,
    pub expected_entities: usize,
    pub actual_entities: usize,
    pub expected_relations: usize,
    pub actual_relations: usize,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractorL2Report {
    pub package: String,
    #[serde(default)]
    pub selected_files: usize,
    #[serde(default)]
    pub coverage_gaps: Vec<String>,
    pub schema_checked: bool,
    pub schema_violations: Vec<String>,
    pub fixtures: Vec<ExtractorFixtureSummary>,
    pub incremental_determinism_passed: Option<bool>,
    /// Identity checks for both scopes and incremental edits for `per_file` extractors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incremental_determinism_detail: Option<String>,
    pub certified: bool,
}

/// The extractor checks are shared, but a test never claims certification.
#[derive(Debug, Serialize)]
pub struct ExtractorTestReport<'a> {
    pub package: &'a str,
    pub selected_files: usize,
    pub coverage_gaps: &'a [String],
    pub schema_checked: bool,
    pub schema_violations: &'a [String],
    pub fixtures: &'a [ExtractorFixtureSummary],
    pub incremental_determinism_passed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incremental_determinism_detail: Option<&'a str>,
    pub passed: bool,
}

impl ExtractorL2Report {
    pub fn as_test_report(&self) -> ExtractorTestReport<'_> {
        ExtractorTestReport {
            package: &self.package,
            selected_files: self.selected_files,
            coverage_gaps: &self.coverage_gaps,
            schema_checked: self.schema_checked,
            schema_violations: &self.schema_violations,
            fixtures: &self.fixtures,
            incremental_determinism_passed: self.incremental_determinism_passed,
            incremental_determinism_detail: self.incremental_determinism_detail.as_deref(),
            passed: self.certified,
        }
    }
}
