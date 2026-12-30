//! Collect monotonic durations on the hot path. Only materialize report rows on request.
use siv_ir::{
    profile::{BackendProfile, ExtractorProfile, RuleProfile, RunProfile},
    verdict::GuaranteeReport,
};
use siv_store::ExtractorRunStats;
use std::time::{Duration, Instant};

pub(crate) struct Timings {
    start: Instant,
    last: Instant,
    stages: Vec<(&'static str, Duration)>,
    pub extractors: Vec<(ExtractorRunStats, Duration)>,
    pub rules: Vec<RuleTiming>,
}

pub(crate) struct RuleTiming {
    start: Instant,
    elapsed: Duration,
    pub backends: Vec<Duration>,
}

impl RuleTiming {
    pub fn start() -> Self {
        Self {
            start: Instant::now(),
            elapsed: Duration::ZERO,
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
            extractors: Vec::new(),
            rules: Vec::new(),
        }
    }

    pub fn stage(&mut self, name: &'static str) {
        let now = Instant::now();
        self.stages.push((name, now - self.last));
        self.last = now;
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
                    elapsed_ms: ms(t.elapsed),
                    subjects: v.entities_evaluated,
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
