//! L2 fidelity certification (ADR-007), split by concern:
//!
//! * [`report`]: public report types and run bounds;
//! * [`ruleset`]: ruleset-package certification (L0, shared scenarios, declarative cross-checks);
//! * [`worlds`]: Z3 world synthesis and the SMT <-> SQL cross-check;
//! * [`tally`]: per-Back-end counters and the certification criteria;
//! * [`oracle`]: fact evaluation with the declarative oracle and custom Back-ends;
//! * [`extractor`] / [`incremental`]: extractor-package certification and its
//!   incremental-determinism check.

pub(crate) mod extractor;
mod incremental;
mod oracle;
mod report;
mod ruleset;
mod tally;
mod worlds;

pub(crate) use oracle::{
    empty_binder, eval_single_rule_on_facts, run_custom_backend_on_facts,
    run_custom_backend_on_facts_in,
};

pub use extractor::certify_extractor_package;
pub use report::{
    BackendL2Summary, BackendTestSummary, DiscrepancyKind, DiscrepancySample,
    ExtractorFixtureSummary, ExtractorL2Report, ExtractorTestReport, L2Report, MAX_DIFF_SCOPE,
    MAX_DISCREPANCY_SAMPLES, MIN_DIFF_SCOPE, RuleTestReport, ScenarioObservation, ScenarioOutcome,
};
pub use ruleset::{
    certify_ruleset_package, certify_ruleset_package_in,
    certify_ruleset_package_with_oracle_tamper, test_ruleset_package, test_ruleset_package_in,
};
