//! A single completed consistency result per project. Facts, baselines and project
//! exceptions do not enter the solver. A hit never substitutes for checking those
//! inputs, a redundancy sweep, a scenario query or package certification.
use crate::certification::{FormalRuleSemantics, metamodel_schema_digest};
use siv_process::{SubprocessSpec, resolve_program};
use siv_solver::{MergedModel, SolverConfig};
use siv_store::{FactStore, hash_file_streaming, sha256_hex};
use std::path::PathBuf;

// Bump when changing the encoding, required probes, or the meaning of success,
// even if the SIV release version stays the same.
const ANALYSIS: &str = "runtime-l1-consistency-v4";

pub(crate) struct Entry {
    key: String,
    solver: (PathBuf, String),
}

fn solver_identity(cfg: &SolverConfig) -> Option<(PathBuf, String)> {
    let path = resolve_program(&SubprocessSpec::new(&cfg.binary, ["-in", "-smt2"])).ok()?;
    let digest = hash_file_streaming(&path).ok()?;
    Some((path, digest))
}

impl Entry {
    pub fn prepare(model: &MergedModel, cfg: &SolverConfig) -> Option<Self> {
        cfg.validate().ok()?;
        let solver = solver_identity(cfg)?;
        let names: Vec<_> = model.env.metamodels.keys().cloned().collect();
        let schema = metamodel_schema_digest(&model.env, &names);
        let rules: Vec<_> = model
            .rules
            .iter()
            .map(|r| {
                // The temporal keyword enables a two-snapshot encoding even
                // when this particular assertion mentions only current data.
                // Author permission can change a guard's reachability. Project
                // baseline contents still have no effect on the proof.
                let sig = model.env.rules.get(&r.name);
                let temporal = sig.is_some_and(|s| s.temporal);
                let eligible = sig.is_some_and(|s| s.allow_baseline);
                (
                    &r.name,
                    &r.params,
                    temporal,
                    eligible,
                    FormalRuleSemantics::from(r),
                )
            })
            .collect();
        let inputs = serde_json::to_vec(&(
            ANALYSIS,
            env!("CARGO_PKG_VERSION"),
            cfg.scope,
            cfg.timeout_ms,
            &cfg.binary,
            &solver,
            schema,
            rules,
            &model.bound_classes,
            &model.bound_relations,
        ))
        .ok()?;
        Some(Self {
            key: sha256_hex(&inputs),
            solver,
        })
    }

    pub fn matches(&self, store: &FactStore) -> bool {
        // The marker *is* the entire cached result. Invalid or unreadable
        // contents are a miss. No report or solver response is deserialized.
        store
            .connection()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM main.l1_consistency WHERE slot=1 AND digest=?1)",
                [&self.key],
                |row| row.get(0),
            )
            .unwrap_or(false)
    }

    pub fn save_if_unchanged(self, store: &FactStore, cfg: &SolverConfig) {
        if solver_identity(cfg).as_ref() != Some(&self.solver) {
            return;
        }
        // Cache publication is optional. Never replace a real verdict with a cache write error.
        if let Err(error) = store.connection().execute(
            "INSERT OR REPLACE INTO main.l1_consistency (slot, digest) VALUES (1, ?1)",
            [&self.key],
        ) {
            eprintln!("warning: could not cache L1 consistency: {error}");
        }
    }
}
