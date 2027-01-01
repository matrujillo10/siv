//! Per-Back-end running counters (FP / FN / technical errors / semantics mismatches) and the
//! certification criteria derived from them (ADR-007).

use super::report::{DiscrepancyKind, DiscrepancySample, MAX_DISCREPANCY_SAMPLES};
use siv_ir::manifest::ErrorDirection;
use siv_ir::verdict::{BackendVerdict, Regime, VerdictStatus};

/// Running counters of one Back-end's certification.
#[derive(Default)]
pub(super) struct Tally {
    pub(super) scenarios_run: usize,
    pub(super) scenarios_failed: usize,
    pub(super) scenarios_skipped: usize,
    pub(super) diff_tested: usize,
    pub(super) positive_tested: usize,
    pub(super) positive_exercising_guard: usize,
    pub(super) negative_tested: usize,
    pub(super) fps: usize,
    pub(super) fns: usize,
    pub(super) tech_errors: usize,
    pub(super) mismatches: usize,
    pub(super) discrepancies: Vec<DiscrepancySample>,
}

impl Tally {
    pub(super) fn sample_room(&self, mismatch: bool) -> bool {
        self.discrepancies
            .iter()
            .filter(|d| (d.kind == DiscrepancyKind::SemanticsMismatch) == mismatch)
            .count()
            < MAX_DISCREPANCY_SAMPLES
    }

    /// Records a Back-end vs. oracle disagreement (counted always, sampled up to the cap).
    pub(super) fn record_backend_discrepancy(
        &mut self,
        source: String,
        oracle_status: VerdictStatus,
        bv: &BackendVerdict,
    ) {
        let (kind, detail) = classify_discrepancy(oracle_status, bv);
        match kind {
            DiscrepancyKind::Fp => self.fps += 1,
            DiscrepancyKind::Fn => self.fns += 1,
            DiscrepancyKind::Error => self.tech_errors += 1,
            DiscrepancyKind::SemanticsMismatch => {}
        }
        if self.sample_room(false) {
            self.discrepancies.push(DiscrepancySample {
                source,
                kind,
                frontend_status: oracle_status,
                backend_status: bv.status,
                detail,
            });
        }
    }

    /// Records an SMT/SQL disagreement. It is *not* a Back-end discrepancy: no FP/FN/ERR counter
    /// moves, but certification fails.
    pub(super) fn record_semantics_mismatch(
        &mut self,
        source: String,
        oracle_status: VerdictStatus,
        detail: String,
    ) {
        self.mismatches += 1;
        if self.sample_room(true) {
            self.discrepancies.push(DiscrepancySample {
                source,
                kind: DiscrepancyKind::SemanticsMismatch,
                frontend_status: oracle_status,
                backend_status: VerdictStatus::Skipped,
                detail,
            });
        }
    }

    /// Certification criteria (ADR-007):
    /// - never with a technical error, a failed scenario, or an SMT/SQL semantics mismatch
    ///   (the oracle itself is then untrustworthy, whatever the Back-end did);
    /// - `exact_static`: 0 FP, 0 FN;
    /// - `soundy_static`: 0 discrepancies in the opposite direction of `error_direction`.
    pub(super) fn certified(&self, regime: Regime, direction: Option<ErrorDirection>) -> bool {
        if self.tech_errors > 0 || self.scenarios_failed > 0 || self.mismatches > 0 {
            return false;
        }
        match regime {
            Regime::SoundyStatic => match direction {
                Some(ErrorDirection::Fn) => self.fps == 0,
                Some(ErrorDirection::Fp) => self.fns == 0,
                None => self.fps == 0 && self.fns == 0,
            },
            _ => self.fps == 0 && self.fns == 0,
        }
    }
}

pub(super) fn classify_discrepancy(
    frontend: VerdictStatus,
    bv: &BackendVerdict,
) -> (DiscrepancyKind, String) {
    if bv.status == VerdictStatus::Error {
        let msg = bv
            .error
            .as_ref()
            .map(|e| format!("{:?}: {}", e.kind, e.stderr_excerpt))
            .unwrap_or_else(|| "backend error".to_string());
        return (DiscrepancyKind::Error, msg);
    }
    match (frontend, bv.status) {
        (VerdictStatus::Pass, VerdictStatus::Fail) => (
            DiscrepancyKind::Fp,
            "False Positive: Front-end allows world, Back-end reported FAIL".to_string(),
        ),
        (VerdictStatus::Fail, VerdictStatus::Pass) => (
            DiscrepancyKind::Fn,
            "False Negative: Front-end forbids world, Back-end reported PASS".to_string(),
        ),
        _ => (
            DiscrepancyKind::Error,
            format!(
                "unexpected status mismatch: frontend={frontend}, backend={}",
                bv.status
            ),
        ),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use siv_ir::verdict::L2Tier;

    /// A declarative-oracle verdict with the given status and coverage.
    pub(in crate::certifier) fn oracle(
        status: VerdictStatus,
        coverage: Option<usize>,
    ) -> BackendVerdict {
        BackendVerdict {
            backend_id: "declarative:r".to_string(),
            rule: "r".to_string(),
            regime: Regime::ExactStatic,
            l2_tier: L2Tier::DeclarativeExact,
            status,
            blocking_no_evidence: false,
            findings: Vec::new(),
            error: None,
            blind_spots: Vec::new(),
            entities_evaluated: coverage,
            coverage_kind: if coverage.is_some() {
                siv_ir::verdict::CoverageKind::Entities
            } else {
                siv_ir::verdict::CoverageKind::Unknown
            },
        }
    }

    #[test]
    fn semantics_mismatch_fails_certification_without_blaming_the_backend() {
        let mut t = Tally::default();
        assert!(t.certified(Regime::ExactStatic, None));
        t.record_semantics_mismatch("z3:positive@2#0".into(), VerdictStatus::Fail, "d".into());
        assert_eq!(t.mismatches, 1);
        assert_eq!((t.fps, t.fns, t.tech_errors), (0, 0, 0));
        // Not even a lenient `soundy_static` Back-end can certify over a broken oracle
        assert!(!t.certified(Regime::ExactStatic, None));
        assert!(!t.certified(Regime::SoundyStatic, Some(ErrorDirection::Fn)));
        assert!(!t.certified(Regime::SoundyStatic, Some(ErrorDirection::Fp)));
    }

    #[test]
    fn discrepancy_samples_are_capped_per_class_but_always_counted() {
        let mut t = Tally::default();
        let bv = oracle(VerdictStatus::Pass, None);
        for i in 0..(MAX_DISCREPANCY_SAMPLES + 7) {
            t.record_backend_discrepancy(format!("w{i}"), VerdictStatus::Fail, &bv);
            t.record_semantics_mismatch(format!("m{i}"), VerdictStatus::Fail, "d".into());
        }
        assert_eq!(t.fns, MAX_DISCREPANCY_SAMPLES + 7);
        assert_eq!(t.mismatches, MAX_DISCREPANCY_SAMPLES + 7);
        let mm = |k: DiscrepancyKind| t.discrepancies.iter().filter(|d| d.kind == k).count();
        assert_eq!(mm(DiscrepancyKind::Fn), MAX_DISCREPANCY_SAMPLES);
        assert_eq!(
            mm(DiscrepancyKind::SemanticsMismatch),
            MAX_DISCREPANCY_SAMPLES
        );
    }
}
