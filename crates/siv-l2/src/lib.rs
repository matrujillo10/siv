pub mod certifier;
pub mod error;
pub mod render;
pub mod scenario;
pub mod synth;

pub use certifier::{
    BackendL2Summary, DiscrepancyKind, DiscrepancySample, ExtractorFixtureSummary,
    ExtractorL2Report, L2Report, MAX_DIFF_SCOPE, MAX_DISCREPANCY_SAMPLES, MIN_DIFF_SCOPE,
    ScenarioOutcome, certify_extractor_package, certify_ruleset_package,
    certify_ruleset_package_with_oracle_tamper,
};
pub use error::{L2Error, Result};
pub use scenario::{mutate_scenario_facts, scenario_to_facts};
