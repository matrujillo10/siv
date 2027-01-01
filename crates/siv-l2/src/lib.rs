pub mod certifier;
pub mod error;
pub mod governance;
pub mod render;
pub mod scenario;
pub mod synth;

pub use certifier::{
    BackendL2Summary, BackendTestSummary, DiscrepancyKind, DiscrepancySample,
    ExtractorFixtureSummary, ExtractorL2Report, ExtractorTestReport, L2Report, MAX_DIFF_SCOPE,
    MAX_DISCREPANCY_SAMPLES, MIN_DIFF_SCOPE, RuleTestReport, ScenarioObservation, ScenarioOutcome,
    certify_extractor_package, certify_ruleset_package, certify_ruleset_package_in,
    certify_ruleset_package_with_oracle_tamper, test_ruleset_package, test_ruleset_package_in,
};
pub use error::{L2Error, Result};
pub use governance::{
    ExtractorFact, ExtractorFixtureComparison, ExtractorFixtureReplay, FactChange,
    ReplayCompatibility, RulesetReplay, RulesetReplayComparison, ScenarioReplay,
    ScenarioReplayEvidence, compare_extractor_replays, compare_ruleset_replays,
    compare_ruleset_replays_with_active, replay_extractor_fixtures, replay_extractor_fixtures_in,
    replay_ruleset_scenarios, replay_ruleset_scenarios_for_active,
    replay_ruleset_scenarios_for_active_in,
};
pub use scenario::{mutate_scenario_facts, scenario_to_facts};
