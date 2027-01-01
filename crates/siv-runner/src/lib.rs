pub mod aggregator;
pub mod attribution;
pub mod backend_input;
pub mod baseline;
pub mod certification;
pub mod declarative;
pub mod error;
pub mod evidence;
pub mod formal;
mod l1_cache;
mod profile;
pub mod projector;
mod reuse;
pub mod run;
pub mod temporal;
mod tolerances;
pub mod wasm;

pub use aggregator::{InvariantMeta, aggregate_verdicts, build_guarantee_report};
pub use backend_input::{InputScope, build_least_privilege_input};
pub use baseline::{
    BASELINE_SCHEMA_VERSION, BaselineCommand, BaselineError, BaselineFile, BaselineGrowth,
    BaselinePlan, BaselineState, LEGACY_BASELINE_SCHEMA_VERSION, PlanAction, PlanError, RulePlan,
    apply_plan, check_against, describe_entry, fingerprint, fingerprint_v1,
    fingerprint_v1_unparameterized, load_baselines, params_hash, plan_baseline, plan_migrate,
};
pub use certification::{
    CertificationArtifact, CertificationError, CertificationEvidence, CertificationInputs,
    L2_MODELS_PER_POLARITY, RuleKind, RuleSubject, TierResolution, artifact_dir, artifact_path,
    is_certifiable_tier, resolve_backend_tier, revoke_artifact, write_artifact,
};
pub use declarative::{eval_declarative_rule, register_checked_arithmetic};
pub use error::{Result, RunnerError};
pub use evidence::{
    BackendComparison, EvaluationOptions, EvaluationRun, EvidenceState, IdentityDelta, IdentitySet,
    RunComparison, compare_evaluations, evaluate_fixture, evaluate_project,
};
pub use formal::run_formal_backend;
pub use projector::{
    FilterError, MAX_DQ_EXAMPLES, ProjectionResult, canonicalize_entity_enum_attrs,
    data_quality_verdict_for_rule, eval_attr_filter, project_binder_to_sqlite,
    validate_attr_filter,
};
pub use run::{
    ExtractorDiagnostic, RunOptions, RunProjectError, run_project, run_project_detailed,
    run_project_profiled,
};
pub use siv_ir::verdict::{DanglingEndpoint, DataQualityGroup, UnboundRelation};
pub use wasm::{
    DEFAULT_MEMORY_LIMIT_MB, MAX_MEMORY_LIMIT_MB, MODULE_CACHE_ENV, WasmRunOptions,
    run_wasm_backend, run_wasm_backend_with,
};

mod sources;
