//! Keep paired and ordinary producers in the same preflight and failure order.
//! Each snapshot is bound independently before IDs are linked for evaluation.
use super::{RunProjectError, project_binder};
use siv_ir::verdict::SnapshotReport;
use siv_pkg::LoadedProject;
use siv_store::{
    ExtractorRunStats, FactStore, PreparedExtractor, StoreError, TemporalSnapshot,
    extractor::{EntityPair, PreparedTemporal, execute_prepared_extractors},
};
use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    time::{Duration, Instant},
};

pub(super) fn configured(project: &LoadedProject) -> bool {
    project.runtime.extractors.keys().any(|name| {
        project
            .extractors
            .get(name)
            .is_some_and(|ext| ext.manifest.extractor.temporal)
    })
}

pub(super) enum Plan<'a> {
    Current(PreparedExtractor),
    Both(PreparedTemporal<'a>),
}

impl Plan<'_> {
    pub(super) fn active_scope_keys(&self) -> Vec<&str> {
        match self {
            Self::Current(plan) => plan.active_scope_keys(),
            Self::Both(plan) => plan.active_scope_keys(),
        }
    }

    pub(super) fn hashing_time(&self) -> Duration {
        match self {
            Self::Current(plan) => plan.hashing_time(),
            Self::Both(plan) => plan.hashing_time(),
        }
    }
}

/// Keep contiguous ordinary producers eligible for the existing parallel plan.
/// A paired producer consumes its own scope batch and writes both stores before
/// the next batch, preserving deterministic diagnostics and commit order.
pub(super) fn execute_batch(
    plans: Vec<(&str, Plan<'_>)>,
    project: &LoadedProject,
    current: &mut FactStore,
    mut previous: Option<&mut Previous>,
    no_cache: bool,
    jobs: NonZeroUsize,
) -> Vec<siv_store::Result<(ExtractorRunStats, Duration)>> {
    let mut results = Vec::with_capacity(plans.len());
    let mut pending = plans.into_iter().peekable();
    while pending.peek().is_some() {
        let mut ordinary = Vec::new();
        while let Some((_, Plan::Current(plan))) =
            pending.next_if(|(_, p)| matches!(p, Plan::Current(_)))
        {
            ordinary.push(plan);
        }
        if !ordinary.is_empty() {
            results.extend(execute_prepared_extractors(
                ordinary, current, no_cache, jobs,
            ));
            if results
                .last()
                .is_some_and(|result| result.as_ref().is_err_and(StoreError::is_store_wide))
            {
                break;
            }
        }
        if let Some((name, Plan::Both(plan))) = pending.next() {
            let start = Instant::now();
            let prior = previous
                .as_deref_mut()
                .expect("paired extraction requires a previous store");
            let result = prior
                .execute(plan, project, name, current, no_cache)
                .map(|stats| (stats, start.elapsed()));
            let stop = result.as_ref().is_err_and(StoreError::is_store_wide);
            results.push(result);
            if stop {
                break;
            }
        }
    }
    results
}

impl Previous {
    fn execute(
        &mut self,
        mut plan: PreparedTemporal<'_>,
        project: &LoadedProject,
        name: &str,
        current: &mut FactStore,
        no_cache: bool,
    ) -> siv_store::Result<ExtractorRunStats> {
        let pkg = &project.extractors[name].manifest.package;
        self.report
            .previous_targets
            .insert(name.to_owned(), std::mem::take(&mut plan.previous_targets));
        let (batches, stats) = plan.execute_project(current, no_cache)?;
        let scopes = batches
            .iter()
            .map(|scope| {
                (
                    scope.scope_key.as_str(),
                    scope.fingerprint.as_str(),
                    scope.previous.as_slice(),
                )
            })
            .collect::<Vec<_>>();
        self.store
            .replace_scopes_batch(&pkg.name, &pkg.version, &scopes)?;
        // The paired process host checked that shared nodes have the same
        // correspondence in every target. Collapse those repeats once.
        let pairs = batches
            .into_iter()
            .flat_map(|scope| scope.pairs)
            .collect::<BTreeMap<_, _>>();
        for (id, pair) in pairs {
            if self.pairs.insert(id.clone(), pair).is_some() {
                return Err(StoreError::FactSchema(format!(
                    "ambiguous temporal correspondence for '{id}' across producers"
                )));
            }
        }
        Ok(stats)
    }
}

pub(super) struct Previous {
    store: FactStore,
    pairs: BTreeMap<String, EntityPair>,
    report: SnapshotReport,
}

impl Previous {
    pub(super) fn new(roots: Option<&TemporalSnapshot>) -> siv_store::Result<Self> {
        Ok(Self {
            store: FactStore::open_temporary()?,
            pairs: BTreeMap::new(),
            report: SnapshotReport {
                base_commit: roots.map(|r| r.base_commit().to_owned()),
                staged_tree: roots
                    .and_then(TemporalSnapshot::candidate_tree)
                    .map(str::to_owned),
                ..Default::default()
            },
        })
    }

    pub(super) fn link(
        mut self,
        current: &mut FactStore,
        project: &LoadedProject,
    ) -> Result<SnapshotReport, RunProjectError> {
        let projection = project_binder(
            &mut self.store,
            &project.type_env,
            &project.resolved_binder,
            false,
            Some(project),
            &mut Default::default(),
        )
        .map_err(|e| RunProjectError::at("binding", format!("previous snapshot: {e}")))?;
        if !projection.data_quality_errors.is_empty() {
            return Err(RunProjectError::at(
                "binding",
                format!(
                    "previous snapshot: {}",
                    projection.format_data_quality_summary()
                ),
            ));
        }
        crate::temporal::link_previous_projection(
            current,
            &self.store,
            &project.type_env,
            self.pairs
                .iter()
                .map(|(id, pair)| (id.as_str(), pair.previous_id.as_str(), pair.modified)),
        )
        .map_err(|e| RunProjectError::at("binding", e))?;
        Ok(self.report)
    }
}
