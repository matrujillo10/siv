//! Evaluation of facts with the declarative SQL oracle and with custom Back-ends (the shared
//! building blocks of Tier 1 scenarios, Z3 worlds and mutants).

use super::report::ScenarioObservation;
use crate::error::Result;
use crate::scenario::PreviousFacts;
use siv_ir::fact::FactRecord;
use siv_ir::ir::ResolvedBinder;
use siv_ir::manifest::BackendExecution;
use siv_ir::verdict::{BackendVerdict, L2Tier, VerdictStatus};
use siv_lang::TypeEnv;
use siv_pkg::LoadedBackend;
use siv_runner::{
    RuleSubject, build_least_privilege_input, eval_declarative_rule, project_binder_to_sqlite,
    run_wasm_backend,
};
use siv_solver::merger::{MergedModel, MergedRule};
use siv_store::FactStore;
use std::collections::BTreeMap;

pub(super) fn eval_all_declarative_on_facts(
    env: &TypeEnv,
    merged: &MergedModel,
    summaries: &BTreeMap<String, String>,
    facts: &[FactRecord],
    previous: Option<&PreviousFacts>,
) -> Result<(VerdictStatus, Vec<ScenarioObservation>)> {
    let store = project_world(env, facts, &empty_binder(), previous)?;

    // A violation settles the logical expectation, but a later evaluation error
    // invalidates the evidence for the whole scenario.
    let mut observations = Vec::with_capacity(merged.rules.len());
    let mut status = VerdictStatus::Pass;
    let mut first_error = None;
    for rule in &merged.rules {
        let sum = summaries.get(&rule.name).map(String::as_str).unwrap_or("");
        match eval_declarative_rule(store.connection(), merged, rule, sum) {
            Ok(bv) => {
                observations.push(ScenarioObservation::from(&bv));
                if bv.status == VerdictStatus::Fail {
                    status = VerdictStatus::Fail;
                } else if let Err(error) = reject_undecided_oracle(&bv) {
                    first_error.get_or_insert(error);
                }
            }
            Err(error) => {
                first_error.get_or_insert_with(|| error.into());
            }
        }
    }
    first_error.map_or(Ok((status, observations)), Err)
}

/// A declarative `ERROR` verdict (e.g. `i64` overflow, crash, data quality) is neither PASS nor
/// FAIL: the oracle has no answer, so certification must not proceed as if it had one.
pub(super) fn reject_undecided_oracle(bv: &BackendVerdict) -> Result<()> {
    if bv.status == VerdictStatus::Error {
        let (kind, detail) = match &bv.error {
            Some(d) => (Some(d.kind), d.stderr_excerpt.clone()),
            None => (
                None,
                format!("declarative evaluation of rule '{}' failed", bv.rule),
            ),
        };
        if kind == Some(siv_ir::verdict::ErrorKind::IntegerOverflow) {
            return Err(siv_runner::RunnerError::IntegerOverflow(detail).into());
        }
        return Err(crate::error::L2Error::UndecidedOracle {
            rule: bv.rule.clone(),
            kind,
            detail,
        });
    }
    Ok(())
}

fn project_side(env: &TypeEnv, facts: &[FactRecord], binder: &ResolvedBinder) -> Result<FactStore> {
    let mut store = FactStore::open_in_memory()?;
    store.replace_scope_facts("l2", "0", "diff", "h", facts)?;
    let proj = project_binder_to_sqlite(&mut store, env, binder)?;
    if !proj.data_quality_errors.is_empty() {
        return Err(
            siv_runner::RunnerError::DataQuality(proj.format_data_quality_summary()).into(),
        );
    }
    Ok(store)
}

fn project_world(
    env: &TypeEnv,
    facts: &[FactRecord],
    binder: &ResolvedBinder,
    previous: Option<&PreviousFacts>,
) -> Result<FactStore> {
    let mut store = project_side(env, facts, binder)?;
    if let Some(old) = previous {
        let prior = project_side(env, &old.records, &old.binder)?;
        let pairs = old
            .pairs
            .iter()
            .map(|(key, (id, modified))| (key.as_str(), id.as_str(), *modified));
        siv_runner::temporal::link_previous_projection(&mut store, &prior, env, pairs)?;
    }
    Ok(store)
}

pub(crate) fn eval_single_rule_on_facts(
    env: &TypeEnv,
    merged: &MergedModel,
    rule: &MergedRule,
    summary: &str,
    facts: &[FactRecord],
    binder: &ResolvedBinder,
    previous: Option<&PreviousFacts>,
) -> Result<BackendVerdict> {
    let store = project_world(env, facts, binder, previous)?;
    Ok(eval_declarative_rule(
        store.connection(),
        merged,
        rule,
        summary,
    )?)
}

pub(crate) fn run_custom_backend_on_facts(
    lb: &LoadedBackend,
    subject: RuleSubject<'_>,
    facts: &[FactRecord],
) -> Result<BackendVerdict> {
    run_custom_backend_on_facts_in(lb, subject, facts, &empty_binder(), None)
}

pub(crate) fn run_custom_backend_on_facts_in(
    lb: &LoadedBackend,
    subject: RuleSubject<'_>,
    facts: &[FactRecord],
    binder: &ResolvedBinder,
    formal_environment: Option<&siv_runner::formal::FormalEnvironment<'_>>,
) -> Result<BackendVerdict> {
    subject.validate_backend(&lb.manifest)?;
    let mut store = FactStore::open_in_memory()?;
    store.replace_scope_facts("l2", "0", "world", "h", facts)?;
    let proj = project_binder_to_sqlite(&mut store, subject.env(), binder)?;
    if !proj.data_quality_errors.is_empty() {
        return Err(
            siv_runner::RunnerError::DataQuality(proj.format_data_quality_summary()).into(),
        );
    }
    let input = build_least_privilege_input(store.connection(), subject)?;

    let verdict = match &lb.manifest.execution {
        BackendExecution::Programmatic { .. } => {
            run_wasm_backend(&lb.dir, &lb.manifest, &input, L2Tier::Uncertified)
        }
        BackendExecution::Formal { .. } => {
            let environment = formal_environment.copied();
            siv_runner::formal::run_formal_backend_in(
                &lb.dir,
                &lb.manifest,
                &input,
                L2Tier::Uncertified,
                environment,
            )
        }
        BackendExecution::Declarative => unreachable!("validated opaque backends are executable"),
    };
    Ok(verdict)
}

pub(crate) fn empty_binder() -> ResolvedBinder {
    ResolvedBinder {
        name: "l2_direct".to_string(),
        bindings: Vec::new(),
        relation_bindings: Vec::new(),
        unclassified_policies: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siv_ir::verdict::{ErrorDetail, ErrorKind, Regime};

    #[test]
    fn opaque_oracle_rejects_declarative_execution_and_wrong_rule() {
        let file = siv_lang::parse_file(
            "opaque.siv",
            r#"metamodel M { entity Item {} }
               opaque rule pkg.one on M { summary "s" reason "r" docs "d" }
               opaque rule pkg.two on M { summary "s" reason "r" docs "d" }"#,
        )
        .unwrap();
        let env = siv_lang::typecheck_files(&[file]).unwrap();
        let subject = RuleSubject::opaque(&env, "pkg.one").unwrap();
        for (rule, execution) in [
            ("pkg.one", BackendExecution::Declarative),
            (
                "pkg.two",
                BackendExecution::Formal {
                    command: vec!["never-execute".into()],
                },
            ),
        ] {
            let backend = LoadedBackend {
                dir: Default::default(),
                manifest: siv_ir::manifest::BackendManifest {
                    cacheable: false,
                    id: "check".into(),
                    rule: rule.into(),
                    execution,
                    regime: Regime::ExactStatic,
                    blind_spots: Vec::new(),
                    timeout_ms: 1000,
                    memory_limit_mb: None,
                },
            };
            let err = run_custom_backend_on_facts(&backend, subject, &[]).unwrap_err();
            match err {
                crate::L2Error::Certification(siv_runner::CertificationError::NotExecutable(
                    id,
                )) if rule == "pkg.one" => assert_eq!(id, "check"),
                crate::L2Error::Certification(siv_runner::CertificationError::WrongTarget {
                    expected,
                    actual,
                    ..
                }) if rule == "pkg.two" => {
                    assert_eq!(expected, "pkg.one");
                    assert_eq!(actual, "pkg.two");
                }
                other => panic!("unexpected rejection for {rule}: {other:?}"),
            }
        }
    }

    #[test]
    fn reject_undecided_oracle_preserves_error_kind_and_message() {
        let bv = BackendVerdict {
            backend_id: "decl:r".into(),
            rule: "pkg.r".into(),
            regime: Regime::ExactStatic,
            l2_tier: L2Tier::DeclarativeExact,
            status: VerdictStatus::Error,
            blocking_no_evidence: false,
            findings: Vec::new(),
            error: Some(ErrorDetail {
                kind: ErrorKind::Crash,
                backend_id: "decl:r".into(),
                elapsed_ms: 0,
                timeout_ms: 0,
                stderr_excerpt: "sqlite boom".into(),
            }),
            blind_spots: Vec::new(),
            entities_evaluated: None,
            coverage_kind: siv_ir::verdict::CoverageKind::Unknown,
        };
        let err = reject_undecided_oracle(&bv).unwrap_err();
        match err {
            crate::error::L2Error::UndecidedOracle { rule, kind, detail } => {
                assert_eq!(rule, "pkg.r");
                assert_eq!(kind, Some(ErrorKind::Crash));
                assert_eq!(detail, "sqlite boom");
            }
            other => panic!("expected UndecidedOracle, got {other:?}"),
        }

        let mut ov = bv;
        ov.error.as_mut().unwrap().kind = ErrorKind::IntegerOverflow;
        let err = reject_undecided_oracle(&ov).unwrap_err();
        assert!(matches!(
            err,
            crate::error::L2Error::Runner(siv_runner::RunnerError::IntegerOverflow(_))
        ));
    }
}
