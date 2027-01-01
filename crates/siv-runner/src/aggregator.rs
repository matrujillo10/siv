use siv_ir::ast::UnclassifiedPolicy;
use siv_ir::verdict::{
    BackendSummary, BackendVerdict, CoverageKind, Disagreement, DisagreementKind, ExitCode,
    GuaranteeReport, InvariantVerdict, L1Report, L2Tier, REPORT_SCHEMA_VERSION, Regime,
    UnclassifiedFinding, VerdictStatus,
};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct InvariantMeta {
    pub rule: String,
    pub summary: String,
    pub docs: String,
    /// `true` for `opaque` rules: with zero configured Back-ends they report **blocking**
    /// `NO_EVIDENCE` (exit `2`) instead of a silent pass (ADR-010 amendment 2).
    pub opaque: bool,
}

/// Fail-closed Verdict Aggregator (ADR-010):
/// consolidates per-Back-end results into one `InvariantVerdict` per rule and detects
/// cross-regime disagreements (`static` vs `dynamic`).
pub fn aggregate_verdicts(
    metas: &[InvariantMeta],
    backend_verdicts: &[BackendVerdict],
) -> Vec<InvariantVerdict> {
    let mut grouped: BTreeMap<&str, Vec<&BackendVerdict>> = BTreeMap::new();
    for bv in backend_verdicts {
        grouped.entry(bv.rule.as_str()).or_default().push(bv);
    }

    let mut out = Vec::with_capacity(metas.len());
    for meta in metas {
        let items = grouped.get(meta.rule.as_str()).cloned().unwrap_or_default();

        if items.is_empty() {
            out.push(InvariantVerdict {
                rule: meta.rule.clone(),
                summary: meta.summary.clone(),
                docs: meta.docs.clone(),
                status: VerdictStatus::NoEvidence,
                blocking_no_evidence: meta.opaque,
                regimes_run: Vec::new(),
                skipped_regimes: Vec::new(),
                l2_tier: None,
                findings: Vec::new(),
                baselined_findings: Vec::new(),
                stale_baseline_entries: Vec::new(),
                errors: Vec::new(),
                blind_spots: Vec::new(),
                disagreements: Vec::new(),
                entities_evaluated: Some(0),
                coverage_kind: CoverageKind::Unknown,
                opaque: meta.opaque,
                backends: Vec::new(),
                extractors: Vec::new(),
            });
            continue;
        }

        let mut findings = Vec::new();
        let mut errors = Vec::new();
        let mut blind_spots = Vec::new();
        let mut regimes_run = Vec::new();
        let mut skipped_regimes = Vec::new();
        let mut run_tiers: Vec<L2Tier> = Vec::new();

        for bv in &items {
            findings.extend(bv.findings.clone());
            if let Some(err) = &bv.error {
                errors.push(err.clone());
            }
            for bs in &bv.blind_spots {
                if !blind_spots.contains(bs) {
                    blind_spots.push(bs.clone());
                }
            }
            if bv.status == VerdictStatus::Skipped {
                if !skipped_regimes.contains(&bv.regime) {
                    skipped_regimes.push(bv.regime);
                }
            } else {
                if !regimes_run.contains(&bv.regime) {
                    regimes_run.push(bv.regime);
                }
                run_tiers.push(bv.l2_tier);
            }
        }
        // A measured declarative domain takes priority, then the largest
        // fallback count. Keep its unit with the winning measurement, even
        // if the caller lists the custom backend first.
        let (entities_evaluated, coverage_kind) = items
            .iter()
            .filter(|b| b.status != VerdictStatus::Skipped)
            .max_by_key(|b| {
                (
                    b.entities_evaluated.is_some(),
                    b.l2_tier == L2Tier::DeclarativeExact,
                    b.entities_evaluated,
                    b.coverage_kind == CoverageKind::Global,
                )
            })
            .map_or((None, CoverageKind::Unknown), |b| {
                (b.entities_evaluated, b.coverage_kind)
            });
        // Minimum-tier aggregation (ADR-010 amendment 3): the invariant is only as strongly
        // certified as its weakest non-skipped Back-end.
        let l2_tier = L2Tier::weakest(run_tiers);

        // Fail-closed precedence (ADR-010): FAIL > ERROR > blocking NO_EVIDENCE > non-blocking NO_EVIDENCE > PASS > SKIPPED
        let has_fail = items.iter().any(|b| b.status == VerdictStatus::Fail);
        let has_error = items.iter().any(|b| b.status == VerdictStatus::Error);
        let has_blocking_ne = items
            .iter()
            .any(|b| b.status == VerdictStatus::NoEvidence && b.blocking_no_evidence);
        let has_pass = items.iter().any(|b| b.status == VerdictStatus::Pass);
        let all_skipped = items.iter().all(|b| b.status == VerdictStatus::Skipped);

        let (status, blocking_no_evidence) = if has_fail {
            (VerdictStatus::Fail, false)
        } else if has_error {
            (VerdictStatus::Error, false)
        } else if has_blocking_ne {
            (VerdictStatus::NoEvidence, true)
        } else if has_pass {
            (VerdictStatus::Pass, false)
        } else if all_skipped {
            (VerdictStatus::Skipped, false)
        } else {
            (VerdictStatus::NoEvidence, false)
        };

        // Cross-regime disagreement detection (static vs dynamic)
        let mut disagreements = Vec::new();
        let static_verdicts: Vec<&&BackendVerdict> = items
            .iter()
            .filter(|b| matches!(b.regime, Regime::ExactStatic | Regime::SoundyStatic))
            .filter(|b| matches!(b.status, VerdictStatus::Pass | VerdictStatus::Fail))
            .collect();
        let dynamic_verdicts: Vec<&&BackendVerdict> = items
            .iter()
            .filter(|b| matches!(b.regime, Regime::Dynamic | Regime::Live))
            .filter(|b| matches!(b.status, VerdictStatus::Pass | VerdictStatus::Fail))
            .collect();

        if !static_verdicts.is_empty() && !dynamic_verdicts.is_empty() {
            let st_status = if static_verdicts
                .iter()
                .any(|b| b.status == VerdictStatus::Fail)
            {
                VerdictStatus::Fail
            } else {
                VerdictStatus::Pass
            };
            let dy_status = if dynamic_verdicts
                .iter()
                .any(|b| b.status == VerdictStatus::Fail)
            {
                VerdictStatus::Fail
            } else {
                VerdictStatus::Pass
            };
            if st_status == VerdictStatus::Pass && dy_status == VerdictStatus::Fail {
                disagreements.push(Disagreement {
                    rule: meta.rule.clone(),
                    kind: DisagreementKind::StaticBlindSpot,
                    static_status: st_status,
                    dynamic_status: dy_status,
                });
            } else if st_status == VerdictStatus::Fail && dy_status == VerdictStatus::Pass {
                disagreements.push(Disagreement {
                    rule: meta.rule.clone(),
                    kind: DisagreementKind::PossibleStaticFpOrUnexercisedBranch,
                    static_status: st_status,
                    dynamic_status: dy_status,
                });
            }
        }

        out.push(InvariantVerdict {
            rule: meta.rule.clone(),
            summary: meta.summary.clone(),
            docs: meta.docs.clone(),
            status,
            blocking_no_evidence,
            regimes_run,
            skipped_regimes,
            l2_tier,
            findings,
            baselined_findings: Vec::new(),
            stale_baseline_entries: Vec::new(),
            errors,
            blind_spots,
            disagreements,
            entities_evaluated,
            coverage_kind,
            opaque: meta.opaque,
            backends: items
                .iter()
                .map(|bv| BackendSummary {
                    backend_id: bv.backend_id.clone(),
                    regime: bv.regime,
                    l2_tier: bv.l2_tier,
                    status: bv.status,
                    entities_evaluated: bv.entities_evaluated,
                    coverage_kind: bv.coverage_kind,
                    blind_spots: bv.blind_spots.clone(),
                })
                .collect(),
            extractors: Vec::new(),
        });
    }

    out
}

/// Converts vacuous or unknown-coverage `PASS` verdicts (`entities_evaluated` is `None` or `Some(0)`)
/// into blocking `NO_EVIDENCE` when `siv run --strict-coverage` is enabled (ADR-010).
/// `ERROR` and `FAIL` verdicts are left untouched.
pub fn apply_strict_coverage(verdicts: &mut [InvariantVerdict]) {
    for v in verdicts {
        if v.status == VerdictStatus::Pass && v.entities_evaluated.unwrap_or(0) == 0 {
            v.status = VerdictStatus::NoEvidence;
            v.blocking_no_evidence = true;
        }
    }
}

/// Builds the full `GuaranteeReport` and derives the exact semantic CLI exit code (ADR-011).
pub fn build_guarantee_report(
    project: String,
    verdicts: Vec<InvariantVerdict>,
    opaque_rules: Vec<String>,
    unclassified: Vec<UnclassifiedFinding>,
) -> (GuaranteeReport, ExitCode) {
    let mut passed = 0;
    let mut failed = 0;
    let mut errors = 0;
    let mut no_evidence = 0;
    let mut skipped = 0;
    let mut baselined = 0;
    let mut baselined_findings = 0;
    let mut stale_baseline_entries = 0;
    let mut has_blocking_ne = false;

    for v in &verdicts {
        baselined_findings += v.baselined_findings.len();
        stale_baseline_entries += v.stale_baseline_entries.len();
        match v.status {
            VerdictStatus::Pass => passed += 1,
            VerdictStatus::Fail => failed += 1,
            VerdictStatus::Error => errors += 1,
            VerdictStatus::NoEvidence => {
                no_evidence += 1;
                if v.blocking_no_evidence {
                    has_blocking_ne = true;
                }
            }
            VerdictStatus::Skipped => skipped += 1,
            // Non-blocking: every violation is recorded in the committed baseline (ADR-013).
            VerdictStatus::Baselined => baselined += 1,
        }
    }

    let has_blocking_unclassified = unclassified
        .iter()
        .any(|u| u.policy == UnclassifiedPolicy::Fail);

    // Semantic exit code precedence (ADR-011): ERROR (3) > FAIL (1) > blocking NO_EVIDENCE (2) > PASS / BASELINED (0)
    let exit_code = if errors > 0 {
        ExitCode::Error
    } else if failed > 0 {
        ExitCode::Fail
    } else if has_blocking_ne || has_blocking_unclassified {
        ExitCode::NoEvidence
    } else {
        ExitCode::Pass
    };

    let report = GuaranteeReport {
        profile: None,
        schema_version: REPORT_SCHEMA_VERSION,
        project,
        total_invariants: verdicts.len(),
        passed,
        failed,
        errors,
        no_evidence,
        skipped,
        baselined,
        baselined_findings,
        stale_baseline_entries,
        opaque_rules,
        l1: L1Report::not_run(),
        extractors: Vec::new(),
        unclassified,
        dangling_endpoints: Vec::new(),
        blocking_dangling_endpoints: false,
        unbound_relations: Vec::new(),
        baseline_warnings: Vec::new(),
        exempted_findings: Vec::new(),
        stale_exceptions: Vec::new(),
        data_quality_unattributed: Vec::new(),
        verdicts,
        exit_code,
    };
    (report, exit_code)
}
