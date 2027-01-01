//! Actual-system evaluation and identity comparisons for verifier governance.

use crate::baseline::{BaselineState, fingerprint_bytes};
use crate::declarative::{
    CoverageDomain, coverage_domain, overflow_detail, read_count, register_checked_arithmetic,
};
use crate::error::{Result, RunnerError};
use crate::run::{Input, RunProjectError, run_loaded_project};
use rusqlite::{Connection, params};
use serde::Serialize;
use siv_ir::verdict::{BackendVerdict, Finding, GuaranteeReport};
use siv_pkg::LoadedProject;
use siv_solver::MergedModel;
pub use siv_store::comparison::IdentitySet;
use siv_store::comparison::{ComparisonStore, parse_identity};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const FACTS_DB: &str = "facts.db";
const SAMPLE_LIMIT: usize = 10;
const DECLARATIVE: &str = "declarative";

/// Runtime roots and options for a single verifier applied to a system.
#[derive(Debug, Clone)]
pub struct EvaluationOptions {
    pub verification_root: PathBuf,
    pub system_root: PathBuf,
    /// Parent directory for this run's disposable database and subprocess scratch files.
    pub temp_dir: Option<PathBuf>,
    /// Search path for subprocesses of this verifier.
    pub path: Option<OsString>,
    /// Governance's protected reference alone may be evaluated with legacy
    /// unpermitted baseline files excluded. The candidate always validates them.
    pub governance_reference: bool,
    pub allow_stale: bool,
    /// Collect witnesses for declarative failures after the verdict is decided.
    pub explain: bool,
    pub l1: bool,
    /// Only ordinary project runs opt in to concurrent extraction.
    pub(crate) jobs: std::num::NonZeroUsize,
}

impl EvaluationOptions {
    pub fn new(verification_root: impl Into<PathBuf>, system_root: impl Into<PathBuf>) -> Self {
        Self {
            verification_root: verification_root.into(),
            system_root: system_root.into(),
            temp_dir: None,
            path: None,
            governance_reference: false,
            allow_stale: false,
            explain: false,
            l1: false,
            jobs: std::num::NonZeroUsize::MIN,
        }
    }
}

/// Ordinary verdict and an opaque handle to one verifier's comparison evidence.
pub struct EvaluationRun {
    pub report: GuaranteeReport,
    pub baseline_state: BaselineState,
    model: MergedModel,
    evidence: RunEvidence,
    scratch: ScratchDirectory,
}

/// Evaluates a preloaded verifier on the requested system, using a fresh Fact Store.
pub fn evaluate_project(
    project: &LoadedProject,
    options: &EvaluationOptions,
) -> std::result::Result<EvaluationRun, RunProjectError> {
    let mut options = options.clone();
    options.verification_root = canonical_root(&options.verification_root)?;
    options.system_root = canonical_root(&options.system_root)?;
    let parent = options.temp_dir.clone().unwrap_or_else(std::env::temp_dir);
    let scratch = ScratchDirectory::new(&parent).map_err(RunProjectError::loading_error)?;
    let (report, baseline_state, model, evidence) = run_loaded_project(
        project,
        &options,
        &options.verification_root,
        Input::Governance(&scratch.0),
        true,
        false,
        &mut crate::profile::Timings::new(),
    )?;
    Ok(EvaluationRun {
        report,
        baseline_state,
        model,
        evidence,
        scratch,
    })
}

/// Run an end-to-end source fixture through the project's extractor configuration,
/// bindings and rules. No ordinary facts, waivers or persistent stores participate.
pub fn evaluate_fixture(
    project: &LoadedProject,
    files: &BTreeMap<String, Vec<u8>>,
) -> std::result::Result<GuaranteeReport, RunProjectError> {
    evaluate_fixture_with_previous(project, files, None)
}

fn write_sources(
    system: &Path,
    files: &BTreeMap<String, Vec<u8>>,
) -> std::result::Result<(), RunProjectError> {
    use std::io::Write;
    fs::create_dir(system).map_err(RunProjectError::loading_error)?;
    for (key, bytes) in files {
        // Keep fixture names portable. No symlinks or pre-existing files can be
        // supplied by the fixture. Reject path aliases before invoking any code.
        if key.contains(['\\', ':'])
            || key
                .split('/')
                .any(|part| matches!(part, "" | "." | ".." | ".git" | ".siv"))
        {
            return Err(RunProjectError::loading_error(format!(
                "invalid fixture file path {key:?}. Use a project-relative file name with / separators"
            )));
        }
        let path = system.join(key);
        let write = || -> io::Result<()> {
            fs::create_dir_all(path.parent().expect("fixture path has a parent"))?;
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)?
                .write_all(bytes)
        };
        write().map_err(|err| {
            RunProjectError::loading_error(format!("cannot write fixture file {key:?}: {err}"))
        })?;
    }
    Ok(())
}

/// As with [`evaluate_fixture`], the consumer supplies all policy and code. An
/// explicit previous tree may be empty and never falls back to a Git revision.
pub fn evaluate_fixture_with_previous(
    project: &LoadedProject,
    files: &BTreeMap<String, Vec<u8>>,
    previous_files: Option<&BTreeMap<String, Vec<u8>>>,
) -> std::result::Result<GuaranteeReport, RunProjectError> {
    let scratch =
        ScratchDirectory::new(&std::env::temp_dir()).map_err(RunProjectError::loading_error)?;
    let system = scratch.0.join("source");
    write_sources(&system, files)?;
    let previous = scratch.0.join("previous");
    if let Some(files) = previous_files {
        write_sources(&previous, files)?;
    }
    let options = EvaluationOptions::new(canonical_root(&project.root)?, system);
    let (report, state, _, _) = run_loaded_project(
        project,
        &options,
        &options.verification_root,
        Input::Fixture {
            scratch: &scratch.0,
            previous: previous_files.map(|_| previous.as_path()),
        },
        true,
        false,
        &mut crate::profile::Timings::new(),
    )?;
    // Use precisely the same conclusive backend evidence as the runtime. A
    // matching violation cannot conceal a failure of a second backend.
    let mut invalid = Vec::new();
    for verdict in &report.verdicts {
        if !state.conclusive.contains(&verdict.rule) || !verdict.errors.is_empty() {
            invalid.push(format!(
                "{}: inconclusive {} {:?}",
                verdict.rule, verdict.status, verdict.errors
            ));
        }
    }
    for missing in &report.data_quality_unattributed {
        invalid.push(format!("unattributed projection error: {missing:?}"));
    }
    for issue in &report.unclassified {
        if issue.policy == siv_ir::ast::UnclassifiedPolicy::Fail {
            invalid.push(format!("unclassified entity '{}'", issue.entity_id));
        }
    }
    if !invalid.is_empty() {
        return Err(RunProjectError::error(invalid.join("\n")));
    }
    Ok(report)
}

fn canonical_root(root: &Path) -> std::result::Result<PathBuf, RunProjectError> {
    root.canonicalize()
        .map_err(|error| RunProjectError::loading_error(format!("{}: {error}", root.display())))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidenceState {
    Known,
    Opaque,
    Inconclusive,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IdentityDelta {
    pub before: usize,
    pub after: usize,
    pub lost: IdentitySet,
    pub gained: IdentitySet,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendComparison {
    pub rule: String,
    pub backend: String,
    pub state: EvidenceState,
    pub coverage: Option<IdentityDelta>,
    pub violations: IdentityDelta,
    pub exemptions: IdentityDelta,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RunComparison {
    pub backends: Vec<BackendComparison>,
    /// Committed baseline membership, normalized to ADR-013 v2.
    pub baselines: BTreeMap<String, IdentityDelta>,
    pub diagnostics: Vec<String>,
}

pub(crate) enum EvidenceBackend {
    Declarative { enumerable_domain: bool },
    External,
}

#[derive(Debug)]
struct Partition {
    state: EvidenceState,
    error: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct RunEvidence {
    partitions: BTreeMap<(String, String), Partition>,
    pub(crate) diagnostics: Vec<String>,
}

impl RunEvidence {
    pub(crate) fn initialize(conn: &Connection, baselines: &BaselineState) -> Result<()> {
        conn.execute_batch(
            "CREATE TABLE comparison_findings (
                rule TEXT NOT NULL,
                backend TEXT NOT NULL,
                identity BLOB NOT NULL,
                exempt INTEGER NOT NULL,
                PRIMARY KEY (rule, backend, identity)
            ) WITHOUT ROWID;
            CREATE TABLE comparison_baselines (
                rule TEXT NOT NULL,
                identity BLOB NOT NULL,
                measured_field TEXT,
                PRIMARY KEY (rule, identity)
            ) WITHOUT ROWID;",
        )?;
        let tx = conn.unchecked_transaction()?;
        {
            let mut insert =
                tx.prepare("INSERT INTO comparison_baselines(rule, identity, measured_field) VALUES (?1, ?2, ?3)")?;
            for (rule, file) in &baselines.files {
                for entry in &file.entries {
                    let identity =
                        parse_identity(&file.canonical_fingerprint(entry)).ok_or_else(|| {
                            RunnerError::DataQuality(format!(
                                "invalid baseline fingerprint for rule '{rule}'"
                            ))
                        })?;
                    insert.execute(params![rule, identity.as_slice(), file.frozen_field()])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn unavailable(&mut self, rule: &str, backend: &str, reason: String) {
        self.partitions.insert(
            (rule.into(), backend.into()),
            Partition {
                state: EvidenceState::Inconclusive,
                error: Some(reason),
            },
        );
    }

    pub(crate) fn record<'a>(
        &mut self,
        conn: &Connection,
        verdict: &BackendVerdict,
        backend: EvidenceBackend,
        rows: impl IntoIterator<Item = (&'a Finding, bool)>,
    ) -> Result<()> {
        let (backend, state) = match backend {
            EvidenceBackend::Declarative { enumerable_domain } => (
                DECLARATIVE,
                if enumerable_domain {
                    EvidenceState::Known
                } else {
                    EvidenceState::Opaque
                },
            ),
            EvidenceBackend::External => (verdict.backend_id.as_str(), EvidenceState::Opaque),
        };
        let key = (verdict.rule.clone(), backend.to_string());
        if self.partitions.contains_key(&key) {
            return Err(RunnerError::DataQuality(format!(
                "duplicate backend '{backend}' for rule '{}'",
                verdict.rule
            )));
        }
        if !verdict.has_conclusive_findings() {
            let reason = verdict.error.as_ref().map_or_else(
                || format!("backend returned {}", verdict.status),
                |error| error.stderr_excerpt.clone(),
            );
            self.unavailable(&verdict.rule, backend, reason);
            return Ok(());
        }
        let tx = conn.unchecked_transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO comparison_findings(rule, backend, identity, exempt)
                VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT(rule, backend, identity) DO UPDATE SET exempt = exempt OR excluded.exempt",
            )?;
            for (finding, exempt) in rows {
                let identity = parse_identity(&finding.fingerprint).ok_or_else(|| {
                    RunnerError::DataQuality(format!(
                        "invalid violation fingerprint for rule '{}'",
                        verdict.rule
                    ))
                })?;
                insert.execute(params![verdict.rule, backend, identity.as_slice(), exempt])?;
            }
        }
        tx.commit()?;
        self.partitions
            .insert(key, Partition { state, error: None });
        Ok(())
    }
}

/// Compares both verifier runs on their shared system. Missing sides of a partition represent
/// removed or added checks. Backend errors make the partition inconclusive.
pub fn compare_evaluations(
    base: &EvaluationRun,
    candidate: &EvaluationRun,
) -> Result<RunComparison> {
    let store = ComparisonStore::open(
        &base.scratch.0.join(FACTS_DB),
        &candidate.scratch.0.join(FACTS_DB),
    )?;
    let conn = store.connection();
    register_checked_arithmetic(conn)?;
    conn.create_scalar_function(
        "siv_violation_identity",
        -1,
        rusqlite::functions::FunctionFlags::SQLITE_UTF8
            | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let rule: String = ctx.get(0)?;
            let ids = (1..ctx.len())
                .map(|i| ctx.get::<String>(i))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(fingerprint_bytes(&rule, &ids).to_vec())
        },
    )?;

    let keys: BTreeSet<_> = base
        .evidence
        .partitions
        .keys()
        .chain(candidate.evidence.partitions.keys())
        .collect();
    let diagnostics: Vec<_> = [("reference", base), ("proposed", candidate)]
        .into_iter()
        .flat_map(|(side, run)| {
            run.evidence
                .diagnostics
                .iter()
                .map(move |reason| format!("{side}: {reason}"))
        })
        .collect();
    let mut report = RunComparison {
        diagnostics,
        ..RunComparison::default()
    };
    for (rule, backend) in keys {
        let key = (rule.clone(), backend.clone());
        let sides = [
            ("reference", base.evidence.partitions.get(&key)),
            ("proposed", candidate.evidence.partitions.get(&key)),
        ];
        let mut comparison = BackendComparison {
            rule: rule.clone(),
            backend: backend.clone(),
            state: EvidenceState::Known,
            coverage: None,
            violations: IdentityDelta::default(),
            exemptions: IdentityDelta::default(),
            diagnostics: Vec::new(),
        };
        if !report.diagnostics.is_empty() {
            comparison.state = EvidenceState::Inconclusive;
        }
        for (side, partition) in sides {
            if let Some(partition) = partition {
                if partition.state == EvidenceState::Inconclusive {
                    comparison.state = EvidenceState::Inconclusive;
                    if let Some(reason) = &partition.error {
                        comparison.diagnostics.push(format!("{side}: {reason}"));
                    }
                } else if partition.state == EvidenceState::Opaque
                    && comparison.state == EvidenceState::Known
                {
                    comparison.state = EvidenceState::Opaque;
                }
            }
        }
        if comparison.state == EvidenceState::Known {
            match compare_coverage(&store, base, candidate, rule) {
                Ok(delta) => comparison.coverage = Some(delta),
                Err(error) => {
                    comparison.state = EvidenceState::Inconclusive;
                    comparison.diagnostics.push(error.to_string());
                }
            }
        }
        if comparison.state != EvidenceState::Inconclusive {
            comparison.violations = compare_stored(&store, rule, Some(backend), false)?;
            comparison.exemptions = compare_stored(&store, rule, Some(backend), true)?;
        }
        report.backends.push(comparison);
    }

    let rules: BTreeSet<_> = base
        .baseline_state
        .files
        .keys()
        .chain(candidate.baseline_state.files.keys())
        .collect();
    for rule in rules {
        if let (Some(old), Some(current)) = (
            base.baseline_state.files.get(rule),
            candidate.baseline_state.files.get(rule),
        ) {
            current.check_frozen(old)?;
        }
        report
            .baselines
            .insert(rule.clone(), compare_stored(&store, rule, None, false)?);
    }
    Ok(report)
}

fn compare_stored(
    store: &ComparisonStore,
    rule: &str,
    backend: Option<&str>,
    exempt: bool,
) -> Result<IdentityDelta> {
    let (table, filter) = match (backend, exempt) {
        (Some(_), true) => ("comparison_findings", "AND backend = ?2 AND exempt = 1"),
        (Some(_), false) => ("comparison_findings", "AND backend = ?2"),
        (None, _) => ("comparison_baselines", ""),
    };
    let mut args = vec![rule];
    args.extend(backend);
    let count = |schema| {
        store.connection().query_row(
            &format!("SELECT COUNT(*) FROM {schema}.{table} WHERE rule = ?1 {filter}"),
            rusqlite::params_from_iter(args.iter()),
            read_count,
        )
    };
    // Compare the field on the grant only. Violation identity and the
    // approval evidence sample keep the canonical rule/tuple fingerprint.
    let same_grant = if backend.is_none() {
        "AND b.measured_field IS a.measured_field"
    } else {
        ""
    };
    let delta = |source, target| {
        store.summarize(
            &format!(
                "SELECT a.identity FROM {source}.{table} a WHERE a.rule = ?1 {filter}
                 AND NOT EXISTS (SELECT 1 FROM {target}.{table} b WHERE b.identity = a.identity
                 AND b.rule = ?1 {filter} {same_grant})"
            ),
            rusqlite::params_from_iter(args.iter()),
            SAMPLE_LIMIT,
        )
    };
    Ok(IdentityDelta {
        before: count("reference")?,
        after: count("proposed")?,
        lost: delta("reference", "proposed")?,
        gained: delta("proposed", "reference")?,
    })
}

fn compare_coverage(
    store: &ComparisonStore,
    base: &EvaluationRun,
    candidate: &EvaluationRun,
    rule: &str,
) -> Result<IdentityDelta> {
    // Re-evaluation for governance must use the same guard semantics as
    // the verdict. A count or identity delta can be the first query to
    // encounter an overflow. Discard partial results and retry both sides.
    match compare_coverage_plan(store, base, candidate, rule, false) {
        Err(RunnerError::Sqlite(e) | RunnerError::Store(siv_store::StoreError::Sqlite(e)))
            if overflow_detail(&e).is_some() =>
        {
            compare_coverage_plan(store, base, candidate, rule, true)
        }
        result => result,
    }
}

fn compare_coverage_plan(
    store: &ComparisonStore,
    base: &EvaluationRun,
    candidate: &EvaluationRun,
    rule: &str,
    deferred: bool,
) -> Result<IdentityDelta> {
    let conn = store.connection();
    let domain = |run: &EvaluationRun, schema, prefix| -> Result<Option<CoverageDomain>> {
        run.model
            .rules
            .iter()
            .find(|r| r.name == rule)
            .map(|r| coverage_domain(conn, &run.model, r, schema, prefix, deferred))
            .transpose()
    };
    let before = domain(base, "reference.", "ref_")?;
    let after = domain(candidate, "proposed.", "pr_")?;
    let count = |side: Option<&CoverageDomain>| {
        side.map_or(Ok(0), |side| {
            conn.query_row(&side.select("COUNT(*)", None), [], read_count)
        })
    };
    let delta =
        |source: Option<&CoverageDomain>, target: Option<&CoverageDomain>| -> Result<IdentitySet> {
            let Some(source) = source else {
                return Ok(IdentitySet::default());
            };
            let filter = target
                .filter(|target| target.ids.len() == source.ids.len())
                .map(|target| {
                    let equality: Vec<_> = source
                        .ids
                        .iter()
                        .zip(&target.ids)
                        .map(|(a, b)| format!("{b} = {a}"))
                        .collect();
                    let match_tuple = (!equality.is_empty()).then(|| equality.join(" AND "));
                    format!("NOT EXISTS ({})", target.select("1", match_tuple))
                });
            let arguments = std::iter::once("?1")
                .chain(source.ids.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = source.select(&format!("siv_violation_identity({arguments})"), filter);
            Ok(store.summarize(&sql, [rule], SAMPLE_LIMIT)?)
        };
    Ok(IdentityDelta {
        before: count(before.as_ref())?,
        after: count(after.as_ref())?,
        lost: delta(before.as_ref(), after.as_ref())?,
        gained: delta(after.as_ref(), before.as_ref())?,
    })
}

struct ScratchDirectory(PathBuf);

impl ScratchDirectory {
    fn new(parent: &Path) -> io::Result<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(parent)?;
        let parent = parent.canonicalize()?;
        loop {
            let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let directory = parent.join(format!("siv-eval-{}-{n}", std::process::id()));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&directory) {
                Ok(()) => return Ok(Self(directory)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn evaluation_db_path(scratch: &Path) -> PathBuf {
    scratch.join(FACTS_DB)
}
