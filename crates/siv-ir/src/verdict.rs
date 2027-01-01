use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Current schema version for serialized `GuaranteeReport` JSON output.
///
/// `2`: adds the `BASELINED` verdict status (ADR-013), `Finding.tuple` / `Finding.fingerprint`
/// and the baseline counts/lists. A consumer that only knows `1` would not recognise the new
/// status value, so the bump is deliberate.
///
/// `3`: the CLI tags completed and aborted runs. Only completed runs carry a
/// GuaranteeReport. Abort diagnostics are separate from the numeric error count.
pub const REPORT_SCHEMA_VERSION: u32 = 3;

fn default_report_schema_version() -> u32 {
    REPORT_SCHEMA_VERSION
}

/// Semantic CLI exit codes (ADR-011).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "u8", try_from = "u8")]
#[repr(u8)]
pub enum ExitCode {
    /// All checks passed (no blocking failures).
    Pass = 0,
    /// Invariant violation (`FAIL`) or L0/L1 conflict.
    Fail = 1,
    /// Blocking `NO_EVIDENCE` (active `opaque` rule with no Back-end, or unclassified entity under `fail`).
    NoEvidence = 2,
    /// Technical `ERROR` (syntax/type error, Back-end/Extractor crash or timeout, missing solver).
    Error = 3,
}

impl From<ExitCode> for u8 {
    fn from(code: ExitCode) -> u8 {
        code as u8
    }
}

impl TryFrom<u8> for ExitCode {
    type Error = String;

    fn try_from(value: u8) -> Result<Self, String> {
        match value {
            0 => Ok(ExitCode::Pass),
            1 => Ok(ExitCode::Fail),
            2 => Ok(ExitCode::NoEvidence),
            3 => Ok(ExitCode::Error),
            other => Err(format!("invalid siv exit code: {other} (expected 0..=3)")),
        }
    }
}

impl ExitCode {
    pub fn as_i32(self) -> i32 {
        self as u8 as i32
    }
}

/// The five per-Back-end statuses (ADR-010) plus `Baselined`, which only a consolidated
/// [`InvariantVerdict`] can have: every violation of the rule is recorded in its committed
/// baseline (ADR-013), so the rule is non-blocking while the violations stay visible.
/// No Back-end ever reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VerdictStatus {
    Pass,
    Fail,
    Error,
    NoEvidence,
    Skipped,
    Baselined,
}

impl fmt::Display for VerdictStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VerdictStatus::Pass => f.write_str("PASS"),
            VerdictStatus::Fail => f.write_str("FAIL"),
            VerdictStatus::Error => f.write_str("ERROR"),
            VerdictStatus::NoEvidence => f.write_str("NO_EVIDENCE"),
            VerdictStatus::Skipped => f.write_str("SKIPPED"),
            VerdictStatus::Baselined => f.write_str("BASELINED"),
        }
    }
}

/// Verification regime declared per Back-end (ADR-005).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Regime {
    ExactStatic,
    SoundyStatic,
    Dynamic,
    Live,
}

/// L2 certification strength tier reported in the Guarantee Report (ADR-007 / ADR-010).
///
/// Tiers form an explicit total order used for minimum-tier aggregation (see [`L2Tier::rank`]):
/// `Uncertified < Empirical < Differential < FormalVerified < DeclarativeExact`.
///
/// `DeclarativeExact` is intrinsic (the declarative compiler *is* the semantics of the rule) and
/// therefore sits at the top of the order: it never weakens the minimum taken over a rule's
/// Back-ends, so `min(DeclarativeExact, X) == X` for every custom Back-end tier `X`.
/// `Uncertified` is the floor: a programmatic/formal Back-end without a valid certification artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum L2Tier {
    Uncertified,
    Empirical,
    Differential,
    FormalVerified,
    DeclarativeExact,
}

impl L2Tier {
    /// Explicit strength rank backing the total order (never derived from declaration order).
    pub const fn rank(self) -> u8 {
        match self {
            L2Tier::Uncertified => 0,
            L2Tier::Empirical => 1,
            L2Tier::Differential => 2,
            L2Tier::FormalVerified => 3,
            L2Tier::DeclarativeExact => 4,
        }
    }

    /// Stable serialized name (matches the JSON representation).
    pub const fn as_str(self) -> &'static str {
        match self {
            L2Tier::Uncertified => "uncertified",
            L2Tier::Empirical => "empirical",
            L2Tier::Differential => "differential",
            L2Tier::FormalVerified => "formal_verified",
            L2Tier::DeclarativeExact => "declarative_exact",
        }
    }

    /// Weakest tier of `tiers` (`None` when empty), i.e. the minimum-tier aggregation of ADR-010.
    pub fn weakest(tiers: impl IntoIterator<Item = L2Tier>) -> Option<L2Tier> {
        tiers.into_iter().min()
    }
}

impl PartialOrd for L2Tier {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for L2Tier {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank().cmp(&other.rank())
    }
}

impl fmt::Display for L2Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured technical error context required by ADR-010.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorDetail {
    pub kind: ErrorKind,
    pub backend_id: String,
    pub elapsed_ms: u64,
    pub timeout_ms: u64,
    pub stderr_excerpt: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Timeout,
    Crash,
    InvalidOutput,
    DataQuality,
    /// Exact `Int` arithmetic left the `i64` range: the verdict is unknown, hence `ERROR`.
    IntegerOverflow,
}

/// One closed walk witnessing a failed top-level acyclicity check.
/// The first and last node IDs are equal, including for self-loops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleWitness {
    pub relation: String,
    pub nodes: Vec<String>,
}

/// Operand values from the query which decided a global integer comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedComparison {
    pub left: i64,
    pub operator: String,
    pub right: i64,
    /// False when the comparison itself is forbidden.
    pub expected: bool,
}

/// Every satisfying existential binding or failing universal binding. Keep
/// nested results with the parent that made them relevant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuantifierEvidence {
    pub variable: String,
    pub entity_type: String,
    pub quantifier: QuantifierKind,
    pub matches: Vec<QuantifierMatch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuantifierKind {
    Exists,
    Forall,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuantifierMatch {
    pub entity_id: String,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub values: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nested: Vec<QuantifierEvidence>,
}

/// Display evidence. The fingerprint is based solely on the rule and tuple.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<BaselineReading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<ObservedComparison>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cycles: Vec<CycleWitness>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quantifiers: Vec<QuantifierEvidence>,
    /// A conclusive result may have an incomplete enumeration of witnesses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
}

impl FindingEvidence {
    pub fn is_empty(&self) -> bool {
        self.baseline.is_none()
            && self.comparison.is_none()
            && self.cycles.is_empty()
            && self.quantifiers.is_empty()
            && self.incomplete.is_none()
    }
}

/// Observed during evaluation. Only the policy step supplies a prior limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineReading {
    pub field: String,
    pub current: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<i64>,
}

/// Snapshot of one top-level quantified subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubjectSnapshot {
    Current,
    Previous,
}

/// Actionable violation finding emitted by a Back-end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub rule: String,
    /// The first element of the violating tuple (the only identity a custom Back-end reports).
    /// `__system__` for a rule without top-level `for` variables.
    pub entity_id: String,
    /// Ordered canonical ids of ALL top-level `for` variables of the violating tuple (ADR-013).
    /// Empty for a 0-variable global rule and for Back-end findings that carry only `entity_id`
    /// (the fingerprint then falls back to `[entity_id]`; a tuple is never invented).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tuple: Vec<String>,
    /// One side per tuple element if any subject is historical. The first
    /// side owns source_file and line. Omitted for all-current tuples.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tuple_snapshots: Vec<SubjectSnapshot>,
    /// `sha256:<hex>` violation fingerprint (ADR-013), stamped by the host before applying tolerances. Empty only on findings that have not been through the host yet.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "FindingEvidence::is_empty")]
    pub evidence: FindingEvidence,
    pub message: String,
    pub source_file: String,
    pub line: usize,
}

impl Finding {
    pub fn previous_location(&self) -> bool {
        self.tuple_snapshots.first() == Some(&SubjectSnapshot::Previous)
    }
}

/// One recorded violation of a baseline file `siv/baselines/<rule>.json` (ADR-013 §2).
/// Also the shape of a stale entry in the report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineEntry {
    pub fingerprint: String,
    /// The violating tuple the fingerprint was computed from (empty for a global rule).
    #[serde(default)]
    pub tuple: Vec<String>,
    /// `source_file:line` at freeze time. Informational only, never part of the fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hint: Option<String>,
    /// Additional per-entry metadata (e.g. `reason`, `owner`, `ticket`) preserved across
    /// parse/render and `v1` -> `v2` migration. Never part of the violation fingerprint.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Per-Back-end evaluation result fed into the Verdict Aggregator (ADR-010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendVerdict {
    pub backend_id: String,
    pub rule: String,
    pub regime: Regime,
    pub l2_tier: L2Tier,
    pub status: VerdictStatus,
    pub blocking_no_evidence: bool,
    pub findings: Vec<Finding>,
    pub error: Option<ErrorDetail>,
    pub blind_spots: Vec<String>,
    #[serde(default)]
    pub entities_evaluated: Option<usize>,
    #[serde(default)]
    pub coverage_kind: CoverageKind,
}

impl BackendVerdict {
    /// Whether we can compare the violation set or conclude an earlier finding is gone.
    pub fn has_conclusive_findings(&self) -> bool {
        self.status == VerdictStatus::Pass
            || (self.status == VerdictStatus::Fail && !self.findings.is_empty())
    }
}

/// Per-Back-end line of an invariant verdict (Guarantee Report, ADR-010): which Back-ends ran for
/// the rule, under which regime, at which real L2 tier, and what each one evaluated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendSummary {
    /// The runner reused this backend's raw evidence before applying current policy.
    #[serde(default)]
    pub cache_hit: bool,
    pub backend_id: String,
    pub regime: Regime,
    pub l2_tier: L2Tier,
    pub status: VerdictStatus,
    pub entities_evaluated: Option<usize>,
    #[serde(default)]
    pub coverage_kind: CoverageKind,
    /// Blind spots declared in this Back-end's `backend.toml`.
    pub blind_spots: Vec<String>,
}

/// Cross-regime disagreement record emitted when static and dynamic Back-ends disagree (ADR-010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disagreement {
    pub rule: String,
    pub kind: DisagreementKind,
    pub static_status: VerdictStatus,
    pub dynamic_status: VerdictStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisagreementKind {
    StaticBlindSpot,
    PossibleStaticFpOrUnexercisedBranch,
}

/// Meaning of `entities_evaluated`. A global formula has no countable
/// outer domain. Unknown is reserved for missing measurements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageKind {
    Entities,
    Tuples,
    Witnesses,
    WitnessTuples,
    Global,
    #[default]
    Unknown,
}

/// Consolidated verdict per invariant after fail-closed aggregation (ADR-010).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InvariantVerdict {
    pub rule: String,
    pub summary: String,
    pub docs: String,
    /// Key under `[rulesets]` in `siv/deps.toml` for a package-relative guide.
    /// Keep host-specific and staged checkout paths out of portable reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_package: Option<String>,
    pub status: VerdictStatus,
    pub blocking_no_evidence: bool,
    pub regimes_run: Vec<Regime>,
    pub skipped_regimes: Vec<Regime>,
    pub l2_tier: Option<L2Tier>,
    /// Blocking violations: with baselines present, only those NOT recorded in the baseline.
    pub findings: Vec<Finding>,
    /// Violations recorded in the rule's baseline (non-blocking, ADR-013).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baselined_findings: Vec<Finding>,
    /// Baseline entries whose violation no longer occurs (the rule's evaluation was conclusive).
    /// They fail the run unless `--allow-stale` is passed (ADR-013).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_baseline_entries: Vec<BaselineEntry>,
    pub errors: Vec<ErrorDetail>,
    pub blind_spots: Vec<String>,
    pub disagreements: Vec<Disagreement>,
    #[serde(default)]
    pub entities_evaluated: Option<usize>,
    #[serde(default)]
    pub coverage_kind: CoverageKind,
    /// `true` for `opaque` rules (excluded from L1, evaluated only by configured Back-ends).
    #[serde(default)]
    pub opaque: bool,
    /// Every Back-end that produced a result for this rule (ADR-010 amendment 7).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backends: Vec<BackendSummary>,
    /// Extractors (keys of `[extractors.*]` in `siv/runtime.toml`) whose facts can reach this rule:
    /// they emitted, or declare in their schema, a type of a metamodel the rule ranges over. Their
    /// manifest blind spots (see [`GuaranteeReport::extractors`]) apply to this rule's verdict
    /// (ADR-010 amendment 7). An over-approximation by design.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extractors: Vec<String>,
}

/// Unclassified entity discovered under `unclassified <type> => fail | warn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnclassifiedFinding {
    pub source_type: String,
    pub entity_id: String,
    pub policy: crate::ast::UnclassifiedPolicy,
    pub source_file: String,
    pub line: usize,
}

/// Diagnostic emitted when a projected relation references an endpoint without a raw entity row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DanglingEndpoint {
    pub relation: String,
    pub endpoint_id: String,
    pub role: String,
    pub source_file: String,
    pub line: usize,
}

/// A raw relation name the projector dropped: it is neither a relation of any loaded metamodel
/// (canonical, `Receiver.rel` or, with a compatible source entity, bare) nor the source of a
/// `bind relation`. The facts reach no rule, which is silent and usually intended (an extractor
/// emits more relations than a project uses) but is also what a misspelled or unqualified name
/// looks like. `suggestion` is set when a binding source or declared relation names the same
/// relation in another spelling, which is the signal that the drop is probably a mistake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnboundRelation {
    /// The relation name exactly as the extractor emitted it.
    pub relation: String,
    /// Number of relation facts dropped under this name.
    pub facts: usize,
    /// Lowest dropped location by project-relative `source_file`, then numeric `line`.
    pub source_file: String,
    pub line: usize,
    /// Other spelling(s) of this relation that a binding or metamodel declares, comma separated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// Grouped, bounded projection data-quality error for `(canonical_type, field)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataQualityGroup {
    pub canonical_type: String,
    pub field: String,
    pub expected_ty: String,
    pub count: usize,
    pub examples: Vec<String>,
}

/// Target selection before cache hits and per-file deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetReport {
    pub path: String,
    pub optional: bool,
    pub matched_files: usize,
}

/// One extractor that ran in this `siv run` (Guarantee Report, ADR-010 amendment 7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractorReport {
    #[serde(default)]
    pub targets: Vec<TargetReport>,
    /// Key of the extractor in `siv/runtime.toml` (`[extractors.<name>]`).
    pub name: String,
    /// `package.name` of its `siv.extractor.toml`; also the `extractor_id` of its facts.
    pub package: String,
    pub version: String,
    /// Entities and relations of this extractor in the Fact Store used by this run (fresh or cached).
    pub entities: usize,
    pub relations: usize,
    /// Declared `blind_spots` of its manifest (ADR-012): what the extractor cannot see.
    pub blind_spots: Vec<String>,
}

/// Outcome of project L1 consistency analysis (ADR-008).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum L1State {
    /// The analysis was not requested in this run: nothing is claimed about L1 consistency.
    #[default]
    NotRun,
    /// No `FAIL` or `ERROR` finding (warnings may be present).
    Pass,
    Fail,
    /// The solver could not decide (timeout, `unknown`, missing or crashed solver).
    Error,
}

impl fmt::Display for L1State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            L1State::NotRun => "NOT_RUN",
            L1State::Pass => "PASS",
            L1State::Fail => "FAIL",
            L1State::Error => "ERROR",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum L1Severity {
    Fail,
    Warn,
    Error,
}

/// One finding of the L1 analysis (a conflict, a dead class/rule, a redundant rule, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1Finding {
    /// `snake_case` finding kind of `siv-solver` (`global_unsat`, `dead_bound_class`, ...).
    pub kind: String,
    pub severity: L1Severity,
    pub subject: String,
    pub message: String,
    pub unsat_core: Vec<String>,
}

/// Ordinary runs require consistency. Older reports and comparisons can lack L1 evidence.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct L1Report {
    pub status: L1State,
    /// Whether this run reused the local consistency marker. A missing
    /// field in an older report conveys no evidence of a fresh solver run.
    #[serde(default)]
    pub cache_hit: bool,
    /// Why the status is `not_run`, or the technical failure when it is `error` without findings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_checked: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<L1Finding>,
}

impl L1Report {
    /// The report of a run that did not request the L1 analysis.
    pub fn not_run() -> Self {
        Self {
            status: L1State::NotRun,
            cache_hit: false,
            reason: Some("L1 consistency was not evaluated for this report".into()),
            scope: None,
            rules_checked: None,
            findings: Vec::new(),
        }
    }
}

/// Raw finding tolerated by one or more exceptions, before baseline matching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExemptedFinding {
    pub backend_id: String,
    pub finding: Finding,
    pub exceptions: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExceptionKind {
    Predicate,
    Fingerprint,
}

/// Observed raw violations of one declaration, including zero matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptionUsage {
    pub rule: String,
    pub name: String,
    pub kind: ExceptionKind,
    pub source_file: String,
    pub line: usize,
    /// A rule and ordered tuple count once across backends.
    pub matched_violations: usize,
    /// The project ruleset explicitly leaves the target rule disabled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inactive: bool,
    /// Counts can be partial if evaluation was inconclusive.
    pub conclusive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleException {
    pub rule: String,
    pub name: String,
}

/// Resolved input identity for staged runs and temporal comparisons.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SnapshotReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_tree: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub previous_targets: std::collections::BTreeMap<String, Vec<TargetReport>>,
}

/// Top-level Guarantee Report produced by `siv run` (ADR-010 / ADR-011).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuaranteeReport {
    /// All required evidence was available from a previous valid projection.
    #[serde(default)]
    pub projection_skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<SnapshotReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<crate::profile::RunProfile>,
    #[serde(default = "default_report_schema_version")]
    pub schema_version: u32,
    pub project: String,
    pub total_invariants: usize,
    pub passed: usize,
    pub failed: usize,
    pub errors: usize,
    pub no_evidence: usize,
    pub skipped: usize,
    /// Invariants whose status is `BASELINED`.
    #[serde(default)]
    pub baselined: usize,
    /// Total number of baselined violations over all invariants.
    #[serde(default)]
    pub baselined_findings: usize,
    /// Total number of stale baseline entries over all invariants.
    #[serde(default)]
    pub stale_baseline_entries: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempted_findings: Vec<ExemptedFinding>,
    /// Distinct violation fingerprints across all exceptions and backends.
    #[serde(default)]
    pub exempted_violations: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exception_usage: Vec<ExceptionUsage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_exceptions: Vec<StaleException>,
    /// Rules with unmatched exceptions whose usage cannot yet be determined.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undetermined_exception_rules: Vec<String>,
    pub opaque_rules: Vec<String>,
    /// L1 consistency status (ADR-010 amendment 7).
    #[serde(default = "L1Report::not_run")]
    pub l1: L1Report,
    /// Extractors that ran, with their declared blind spots (ADR-010 amendment 7).
    #[serde(default)]
    pub extractors: Vec<ExtractorReport>,
    pub unclassified: Vec<UnclassifiedFinding>,
    /// Legacy reports only. New runs abort binding on invalid endpoints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dangling_endpoints: Vec<DanglingEndpoint>,
    /// Legacy blocking endpoint marker (ADR-010).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocking_dangling_endpoints: bool,
    /// Raw relation names that bound to nothing, with counts (ADR-010 amendment 9).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unbound_relations: Vec<UnboundRelation>,
    /// Non-blocking baseline diagnostics (orphan files or `params_hash` mismatches, ADR-013).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baseline_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_quality_unattributed: Vec<DataQualityGroup>,
    pub verdicts: Vec<InvariantVerdict>,
    pub exit_code: ExitCode,
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASCENDING: [L2Tier; 5] = [
        L2Tier::Uncertified,
        L2Tier::Empirical,
        L2Tier::Differential,
        L2Tier::FormalVerified,
        L2Tier::DeclarativeExact,
    ];

    #[test]
    fn tier_order_is_explicit_and_total() {
        for (i, a) in ASCENDING.iter().enumerate() {
            assert_eq!(a.rank() as usize, i, "rank of {a} must match its position");
            for (j, b) in ASCENDING.iter().enumerate() {
                assert_eq!(a.cmp(b), i.cmp(&j), "{a} vs {b}");
            }
        }
    }

    #[test]
    fn declarative_exact_never_weakens_a_custom_backend_tier() {
        for x in ASCENDING {
            assert_eq!(L2Tier::weakest([L2Tier::DeclarativeExact, x]), Some(x));
            assert_eq!(L2Tier::weakest([x, L2Tier::DeclarativeExact]), Some(x));
        }
        assert_eq!(
            L2Tier::weakest([L2Tier::Differential, L2Tier::Uncertified]),
            Some(L2Tier::Uncertified)
        );
        assert_eq!(L2Tier::weakest([]), None);
    }

    #[test]
    fn reports_without_the_amendment_7_fields_read_as_l1_not_run() {
        let old = r#"{"project":"p","total_invariants":0,"passed":0,"failed":0,"errors":0,
            "no_evidence":0,"skipped":0,"opaque_rules":[],"unclassified":[],"verdicts":[],
            "exit_code":0}"#;
        let r: GuaranteeReport = serde_json::from_str(old).unwrap();
        assert_eq!(r.l1.status, L1State::NotRun);
        assert!(r.extractors.is_empty());
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["l1"]["status"], "not_run");
        assert!(
            json["l1"]["reason"]
                .as_str()
                .unwrap()
                .contains("not evaluated")
        );
    }

    #[test]
    fn tier_serializes_as_snake_case_and_display_matches() {
        for t in ASCENDING {
            let json = serde_json::to_string(&t).unwrap();
            assert_eq!(json, format!("\"{}\"", t.as_str()));
            assert_eq!(t.to_string(), t.as_str());
            assert_eq!(serde_json::from_str::<L2Tier>(&json).unwrap(), t);
        }
        assert_eq!(L2Tier::Uncertified.as_str(), "uncertified");
    }
}
