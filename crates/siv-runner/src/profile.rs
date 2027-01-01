//! Collect monotonic durations on the hot path. Only materialize report rows on request.
use siv_ir::{
    profile::{BackendProfile, ExtractorProfile, RuleProfile, RunProfile, SolverQueryProfile},
    verdict::GuaranteeReport,
};
use siv_store::ExtractorRunStats;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Subdivide one stage without charging it to the top-level total twice.
/// A disabled timer takes no clock readings and allocates no rows.
#[derive(Default)]
pub(crate) struct Breakdown {
    last: Option<Instant>,
    values: BTreeMap<String, f64>,
}

impl Breakdown {
    pub fn start(&mut self, enabled: bool) {
        self.last = enabled.then(Instant::now);
    }

    pub fn mark(&mut self, name: &'static str) {
        if let Some(last) = &mut self.last {
            let now = Instant::now();
            self.values
                .insert(name.to_owned(), (now - *last).as_secs_f64() * 1000.);
            *last = now;
        }
    }
}

pub(crate) struct Timings {
    start: Instant,
    last: Instant,
    stages: Vec<(&'static str, Duration)>,
    pub detailed: bool,
    pub binding: Breakdown,
    pub l1_cache_hit: bool,
    pub projection_skipped: bool,
    earlier_l1: Duration,
    l1_overlap: Option<Duration>,
    pub solver_queries: Vec<SolverQueryProfile>,
    pub extractors: Vec<(ExtractorRunStats, Duration)>,
    pub rules: Vec<RuleTiming>,
    pub cache_miss_default: &'static str,
    pub cache_misses: BTreeMap<String, &'static str>,
}

pub(crate) struct RuleTiming {
    start: Instant,
    elapsed: Duration,
    pub sql: Breakdown,
    pub cache_hit: bool,
    pub backends: Vec<Duration>,
}

impl RuleTiming {
    pub fn start() -> Self {
        Self {
            start: Instant::now(),
            elapsed: Duration::ZERO,
            sql: Breakdown::default(),
            cache_hit: false,
            backends: Vec::new(),
        }
    }
    pub fn finish(mut self, timings: &mut Timings) {
        self.elapsed = self.start.elapsed();
        timings.rules.push(self);
    }
}

impl Timings {
    pub fn new() -> Self {
        let start = Instant::now();
        Self {
            start,
            last: start,
            stages: Vec::with_capacity(10),
            detailed: false,
            binding: Breakdown::default(),
            l1_cache_hit: false,
            projection_skipped: false,
            earlier_l1: Duration::ZERO,
            l1_overlap: None,
            solver_queries: Vec::new(),
            extractors: Vec::new(),
            rules: Vec::new(),
            cache_miss_default: "disabled",
            cache_misses: BTreeMap::new(),
        }
    }

    pub fn stage(&mut self, name: &'static str) {
        let now = Instant::now();
        let mut elapsed = now - self.last;
        if name == "l1" {
            elapsed += self.earlier_l1;
        }
        self.stages.push((name, elapsed));
        self.last = now;
    }

    /// Charge cache lookup and solver resolution to L1, including on hits.
    pub fn prepared_l1(&mut self) {
        let now = Instant::now();
        self.earlier_l1 = now - self.last;
        self.last = now;
    }

    /// Solver span and extraction span start after the same stage boundary.
    /// Remove time waiting solely for the solver from extraction accounting.
    pub fn parallel_l1(&mut self, start: Instant, end: Instant, extracted: Instant) {
        let overlap = end.min(extracted).saturating_duration_since(start);
        self.earlier_l1 += end - start;
        self.l1_overlap = Some(overlap);
        self.last += end - start - overlap;
    }

    pub fn preflight(&mut self, hashing: Duration) {
        self.stage("discovery");
        let (_, duration) = self.stages.last_mut().unwrap();
        *duration = duration.saturating_sub(hashing);
        self.stages.push(("hashing", hashing));
    }

    pub fn finish(self, report: &GuaranteeReport) -> RunProfile {
        let ms = |d: Duration| d.as_nanos() as f64 / 1_000_000.;
        let total_ms = ms(self.start.elapsed());
        // Reports preserve the order of extraction, rule evaluation and backend dispatch.
        debug_assert_eq!(self.extractors.len(), report.extractors.len());
        debug_assert_eq!(self.rules.len(), report.verdicts.len());
        RunProfile {
            total_ms,
            binding_ms: self.binding.values,
            l1_cache_hit: self.l1_cache_hit,
            projection_skipped: self.projection_skipped,
            l1_overlap_ms: self.l1_overlap.map(ms),
            solver_queries: self.solver_queries,
            stages: self
                .stages
                .into_iter()
                .map(|(name, d)| (name.to_owned(), ms(d)))
                .collect(),
            extractors: self
                .extractors
                .into_iter()
                .zip(&report.extractors)
                .map(|((s, elapsed), e)| {
                    debug_assert_eq!(s.extractor_id, e.package);
                    let scopes = s.cache_hits + s.scopes_extracted;
                    ExtractorProfile {
                        name: e.name.clone(),
                        elapsed_ms: ms(elapsed),
                        files: s.files,
                        git_fingerprints: s.git_fingerprints,
                        cache_env: s.cache_env,
                        cache_hits: s.cache_hits,
                        scopes_extracted: s.scopes_extracted,
                        scopes_removed: s.scopes_removed,
                        hit_rate: (scopes > 0).then(|| s.cache_hits as f64 / scopes as f64),
                        entities: e.entities,
                        relations: e.relations,
                        entities_written: s.entities_written,
                        relations_written: s.relations_written,
                    }
                })
                .collect(),
            rules: self
                .rules
                .into_iter()
                .zip(&report.verdicts)
                .map(|(t, v)| RuleProfile {
                    rule: v.rule.clone(),
                    sql_ms: t.sql.values,
                    cache_hit: t.cache_hit,
                    cache_reason: Some(
                        if t.cache_hit {
                            "reused"
                        } else if t.backends.is_empty() {
                            "not_evaluated"
                        } else {
                            self.cache_misses
                                .get(&v.rule)
                                .copied()
                                .unwrap_or(self.cache_miss_default)
                        }
                        .to_owned(),
                    ),
                    elapsed_ms: ms(t.elapsed),
                    subjects: v.entities_evaluated,
                    coverage_kind: v.coverage_kind,
                    findings: v.findings.len(),
                    // Data quality failures can produce a verdict without running a backend.
                    backends: t
                        .backends
                        .into_iter()
                        .zip(&v.backends)
                        .map(|(d, b)| BackendProfile {
                            backend_id: b.backend_id.clone(),
                            elapsed_ms: ms(d),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}
