//! Keep paired and ordinary producers in the same preflight and failure order.
//! Each snapshot is bound independently before IDs are linked for evaluation.
use super::{RunProjectError, project_binder};
use siv_ir::verdict::SnapshotReport;
use siv_pkg::LoadedProject;
use siv_store::{
    ExtractorRunStats, FactStore, PreparedExtractor, StoreError, TemporalSnapshot,
    execute_prepared_extractor,
    extractor::{EntityPair, PreparedTemporal},
};
use std::{collections::BTreeMap, time::Duration};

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

    pub(super) fn execute(
        self,
        project: &LoadedProject,
        name: &str,
        current: &mut FactStore,
        previous: Option<&mut Previous>,
        no_cache: bool,
    ) -> siv_store::Result<ExtractorRunStats> {
        let mut plan = match self {
            Self::Current(plan) => return execute_prepared_extractor(plan, current, no_cache),
            Self::Both(plan) => plan,
        };
        let prior = previous.expect("paired extraction requires a previous store");
        let pkg = &project.extractors[name].manifest.package;
        let mut stats = std::mem::take(&mut plan.stats);
        prior
            .report
            .previous_targets
            .insert(name.to_owned(), std::mem::take(&mut plan.previous_targets));
        let batches = plan.execute()?;
        let save = |store: &mut FactStore, old: bool| {
            let scopes = batches
                .iter()
                .map(|scope| {
                    (
                        scope.scope_key.as_str(),
                        scope.fingerprint.as_str(),
                        if old {
                            scope.previous.as_slice()
                        } else {
                            scope.current.as_slice()
                        },
                    )
                })
                .collect::<Vec<_>>();
            store.replace_scopes_batch(&pkg.name, &pkg.version, &scopes)
        };
        (stats.entities_written, stats.relations_written) = save(current, false)?;
        save(&mut prior.store, true)?;
        // The paired process host checked that shared nodes have the same
        // correspondence in every target. Collapse those repeats once.
        let pairs = batches
            .into_iter()
            .flat_map(|scope| scope.pairs)
            .collect::<BTreeMap<_, _>>();
        for (id, pair) in pairs {
            if prior.pairs.insert(id.clone(), pair).is_some() {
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
    pub(super) fn new(roots: &TemporalSnapshot) -> siv_store::Result<Self> {
        Ok(Self {
            store: FactStore::open_temporary()?,
            pairs: BTreeMap::new(),
            report: SnapshotReport {
                base_commit: Some(roots.base_commit().to_owned()),
                staged_tree: roots.candidate_tree().map(str::to_owned),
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
