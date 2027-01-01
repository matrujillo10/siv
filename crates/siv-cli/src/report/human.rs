//! Human rendering of the Guarantee Report: a header (totals, L1 status, extractors), one block
//! per rule (status, real L2 tier, coverage, Back-ends, attributed extractors, findings), then
//! sections for blind spots, unclassified entities, dangling endpoints, unbound relations, data
//! quality and opaque rules. Only facts computed by this run are printed; what was not computed says so.

use siv_ir::verdict::{
    BackendSummary, CoverageKind, ExitCode, Finding, GuaranteeReport, InvariantVerdict, L1State,
    L2Tier, VerdictStatus,
};
use std::fmt::Write;

/// Renders `report` as the human text printed by `siv run`.
pub fn render(report: &GuaranteeReport) -> String {
    let mut out = String::new();
    header(&mut out, report);
    if let Some(roots) = &report.snapshots {
        if let Some(tree) = &roots.staged_tree {
            let _ = writeln!(out, "Staged tree {tree}");
        }
        if let Some(base) = &roots.base_commit {
            let _ = writeln!(out, "Temporal merge base {base}");
        }
        for (producer, targets) in &roots.previous_targets {
            for target in targets {
                let _ = writeln!(
                    out,
                    "  {producer} previous target {} matched {} files",
                    target.path, target.matched_files
                );
            }
        }
    }
    // Declarative subject counts exclude predicate scopes, even if a scoped
    // subject is compliant. Fingerprints filter findings only.
    let predicate_rules: std::collections::HashSet<_> = report
        .exception_usage
        .iter()
        .filter(|u| !u.inactive && u.kind == siv_ir::verdict::ExceptionKind::Predicate)
        .map(|u| u.rule.as_str())
        .collect();
    for v in &report.verdicts {
        let scoped = !v.opaque
            && matches!(
                v.coverage_kind,
                CoverageKind::Entities | CoverageKind::Tuples
            )
            && v.entities_evaluated.is_some()
            && predicate_rules.contains(v.rule.as_str());
        rule_block(&mut out, report, v, scoped);
    }
    blind_spots_section(&mut out, report);
    unclassified_section(&mut out, report);
    dangling_section(&mut out, report);
    unbound_section(&mut out, report);
    baseline_warnings_section(&mut out, report);
    exceptions_section(&mut out, report);
    data_quality_section(&mut out, report);
    opaque_section(&mut out, report);
    if let Some(profile) = &report.profile {
        profile_section(&mut out, profile);
    }
    out
}

fn duration(ms: f64) -> String {
    match ms {
        n if n >= 1000. => format!("{:.2} s", n / 1000.),
        n if n >= 1. => format!("{n:.2} ms"),
        n if n >= 0.001 => format!("{:.1} µs", n * 1000.),
        n => format!("{:.0} ns", n * 1_000_000.),
    }
}

fn profile_section(out: &mut String, profile: &siv_ir::profile::RunProfile) {
    let _ = writeln!(
        out,
        "\nExecution profile    {} total",
        duration(profile.total_ms)
    );
    for stage in [
        "project_loading",
        "discovery",
        "hashing",
        "store_open",
        "model_merge",
        "extraction",
        "binding",
        "evaluation",
        "reporting",
        "l1",
    ] {
        if let Some(ms) = profile.stages.get(stage) {
            let _ = writeln!(out, "  {stage:<18} {:>12}", duration(*ms));
            if stage == "binding" {
                for part in [
                    "fact_fingerprints",
                    "read_entities",
                    "read_relations",
                    "schema_and_indexes",
                    "entities",
                    "resolve_relations",
                    "write_relations",
                    "attributes_and_validation",
                    "commit",
                ] {
                    if let Some(elapsed) = profile.binding_ms.get(part) {
                        let _ = writeln!(out, "    {part:<26} {:>12}", duration(*elapsed));
                    }
                }
            }
        }
    }
    if !profile.extractors.is_empty() {
        let _ = writeln!(out, "Extractors (including discovery and hashing)");
    }
    for e in &profile.extractors {
        let rate = e
            .hit_rate
            .map_or_else(|| "n/a".into(), |n| format!("{:.1}%", 100. * n));
        let _ = writeln!(
            out,
            "  {}  {}  {} files  scopes: {} cached ({}), {} extracted, {} removed",
            e.name,
            duration(e.elapsed_ms),
            e.files,
            e.cache_hits,
            rate,
            e.scopes_extracted,
            e.scopes_removed
        );
        let _ = writeln!(
            out,
            "    {} entities, {} relations ({} entities and {} relations written)",
            e.entities, e.relations, e.entities_written, e.relations_written
        );
        if !e.cache_env.is_empty() {
            let _ = write!(out, "    cache environment");
            for (name, present) in &e.cache_env {
                let state = if *present { "set" } else { "unset" };
                let _ = write!(out, " {name:?} ({state})");
            }
            out.push('\n');
        }
    }
    let reused = profile.rules.iter().filter(|r| r.cache_hit).count();
    if reused > 0 {
        let projection = if profile.projection_skipped {
            "skipped"
        } else {
            "rebuilt"
        };
        let _ = writeln!(
            out,
            "  Reused {reused} rule results, projection {projection}"
        );
    }
    let mut rules: Vec<_> = profile.rules.iter().collect();
    rules.sort_by(|a, b| b.elapsed_ms.total_cmp(&a.elapsed_ms));
    if !rules.is_empty() {
        let _ = writeln!(
            out,
            "Slowest rules ({} of {})",
            rules.len().min(10),
            rules.len()
        );
    }
    for rule in rules.into_iter().take(10) {
        let subjects = match (rule.subjects, rule.coverage_kind) {
            (Some(n), _) => n.to_string(),
            (None, CoverageKind::Global) => "n/a".into(),
            (None, _) => "unknown".into(),
        };
        let _ = writeln!(
            out,
            "  {}  {}  subjects={} findings={}",
            rule.rule,
            duration(rule.elapsed_ms),
            subjects,
            rule.findings
        );
        if let Some(reason) = &rule.cache_reason {
            let _ = writeln!(out, "    Raw verification cache: {reason}");
        }
        for b in &rule.backends {
            let _ = writeln!(out, "    {}  {}", b.backend_id, duration(b.elapsed_ms));
        }
        if !rule.sql_ms.is_empty() {
            let _ = writeln!(out, "    Declarative SQL breakdown");
            for part in [
                "lower",
                "prepare_graph",
                "violations",
                "coverage",
                "exception_domain",
                "witnesses",
            ] {
                if let Some(elapsed) = rule.sql_ms.get(part) {
                    let _ = writeln!(out, "      {part:<18} {:>12}", duration(*elapsed));
                }
            }
        }
    }
    if let Some(overlap) = profile.l1_overlap_ms {
        let _ = writeln!(out, "  L1 and extraction overlap {}", duration(overlap));
    }
    if profile.l1_cache_hit {
        let _ = writeln!(out, "  L1 consistency cache hit (no solver queries)");
    }
    if !profile.solver_queries.is_empty() {
        let mut queries: Vec<_> = profile.solver_queries.iter().collect();
        queries.sort_by(|a, b| b.elapsed_ms.total_cmp(&a.elapsed_ms));
        let _ = writeln!(
            out,
            "Slowest solver queries ({} of {})",
            queries.len().min(10),
            queries.len()
        );
        for q in queries.into_iter().take(10) {
            let _ = writeln!(
                out,
                "  {}  {}  {}  {}",
                q.kind,
                q.subject,
                q.result,
                duration(q.elapsed_ms)
            );
        }
    }
}

fn header(out: &mut String, report: &GuaranteeReport) {
    let _ = writeln!(
        out,
        "Guarantee Report ({}) — total={} pass={} fail={} error={} no_evidence={} skipped={} unclassified={}",
        report.project,
        report.total_invariants,
        report.passed,
        report.failed,
        report.errors,
        report.no_evidence,
        report.skipped,
        report.unclassified.len()
    );
    if report.baselined > 0 || report.stale_baseline_entries > 0 {
        let _ = writeln!(
            out,
            "  baselined={} ({} baselined violation(s), {} stale baseline entr{})",
            report.baselined,
            report.baselined_findings,
            report.stale_baseline_entries,
            if report.stale_baseline_entries == 1 {
                "y"
            } else {
                "ies"
            }
        );
    }
    if report.projection_skipped {
        let _ = writeln!(out, "  Projection: skipped (cached evidence)");
    }
    // Distinguish a successful local replay from a fresh solver run.
    let l1 = &report.l1;
    match l1.status {
        L1State::NotRun => {
            let _ = writeln!(
                out,
                "  L1 consistency: NOT RUN ({})",
                l1.reason.as_deref().unwrap_or("not computed by this run")
            );
        }
        _ => {
            let scope = l1.scope.map(|s| format!(", scope={s}")).unwrap_or_default();
            let rules = l1
                .rules_checked
                .map(|n| format!(", rules={n}"))
                .unwrap_or_default();
            let source = if l1.cache_hit { " (cached)" } else { "" };
            let _ = writeln!(out, "  L1 consistency: {}{scope}{rules}{source}", l1.status);
            if let Some(reason) = &l1.reason {
                let _ = writeln!(out, "    ! {reason}");
            }
            for f in &l1.findings {
                let sev = match f.severity {
                    siv_ir::verdict::L1Severity::Fail => "FAIL",
                    siv_ir::verdict::L1Severity::Warn => "WARN",
                    siv_ir::verdict::L1Severity::Error => "INCONCLUSIVE",
                };
                let _ = writeln!(out, "    - [{sev}] {}: {}", f.subject, f.message);
                if !f.unsat_core.is_empty() {
                    let _ = writeln!(out, "      conflicting core: {}", f.unsat_core.join(", "));
                }
            }
        }
    }
    if report.extractors.is_empty() {
        let _ = writeln!(out, "  Extractors: none ran (facts only from `siv ingest`)");
    } else {
        let _ = writeln!(out, "  Extractors ({}):", report.extractors.len());
        for e in &report.extractors {
            let _ = writeln!(
                out,
                "    - {} {} — {} entities, {} relations, {} declared blind spot(s)",
                e.name,
                e.version,
                e.entities,
                e.relations,
                e.blind_spots.len()
            );
            for target in &e.targets {
                let kind = if target.optional {
                    "optional"
                } else {
                    "required"
                };
                let _ = writeln!(
                    out,
                    "      target {} ({kind}): {} matched file{}",
                    target.path,
                    target.matched_files,
                    if target.matched_files == 1 { "" } else { "s" }
                );
            }
        }
    }
}

fn exceptions_section(out: &mut String, report: &GuaranteeReport) {
    if !report.exception_usage.is_empty() {
        let _ = writeln!(
            out,
            "\nException usage ({} distinct exempted violations):",
            report.exempted_violations
        );
        for usage in &report.exception_usage {
            let kind = match usage.kind {
                siv_ir::verdict::ExceptionKind::Predicate => "predicate",
                siv_ir::verdict::ExceptionKind::Fingerprint => "fingerprint",
            };
            let partial = if usage.inactive {
                " (rule inactive)"
            } else if usage.conclusive {
                ""
            } else {
                " (inconclusive)"
            };
            let _ = writeln!(
                out,
                "  - {} on {} ({kind}, {}:{}): {} matched{partial}",
                usage.name, usage.rule, usage.source_file, usage.line, usage.matched_violations
            );
        }
    }
    if !report.exempted_findings.is_empty() {
        let _ = writeln!(
            out,
            "\nExempted backend findings ({}):",
            report.exempted_findings.len()
        );
        for exemption in &report.exempted_findings {
            let finding = &exemption.finding;
            let _ = writeln!(
                out,
                "  - [EXEMPTED] {} ({}, {}) by {}",
                finding.rule,
                exemption.backend_id,
                finding.entity_id,
                exemption.exceptions.join(", "),
            );
        }
    }
    for rule in &report.undetermined_exception_rules {
        let _ = writeln!(
            out,
            "Exception usage undetermined for {rule} (inconclusive evaluation)"
        );
    }
    if !report.stale_exceptions.is_empty() {
        let _ = writeln!(
            out,
            "\nStale exceptions ({}):",
            report.stale_exceptions.len()
        );
        for exception in &report.stale_exceptions {
            let _ = writeln!(out, "  - {} on {}", exception.name, exception.rule);
        }
    }
}

fn coverage_label(kind: CoverageKind, count: Option<usize>) -> String {
    let Some(n) = count else {
        return if kind == CoverageKind::Global {
            "global rule, subject count not applicable".to_string()
        } else {
            "coverage unknown".to_string()
        };
    };
    let unit = match (kind, n) {
        (CoverageKind::Tuples, 1) => "tuple",
        (CoverageKind::Tuples, _) => "tuples",
        (CoverageKind::Witnesses, 1) => "witness",
        (CoverageKind::Witnesses, _) => "witnesses",
        (CoverageKind::WitnessTuples, 1) => "witness tuple",
        (CoverageKind::WitnessTuples, _) => "witness tuples",
        (_, 1) => "entity",
        _ => "entities",
    };
    format!("{n} {unit}")
}

fn status_label(v: &InvariantVerdict, scoped: bool) -> String {
    match (v.status, v.entities_evaluated) {
        (VerdictStatus::Pass, Some(0)) if !scoped => format!(
            "PASS ({} evaluated)",
            coverage_label(v.coverage_kind, Some(0))
        ),
        (VerdictStatus::Pass, None) if v.coverage_kind == CoverageKind::Global => {
            "PASS".to_string()
        }
        (VerdictStatus::Pass, None) => "PASS (coverage unknown)".to_string(),
        (status, _) => status.to_string(),
    }
}

fn rule_block(out: &mut String, report: &GuaranteeReport, v: &InvariantVerdict, scoped: bool) {
    let tier = v
        .l2_tier
        .map(|t| t.to_string())
        .unwrap_or_else(|| "none".to_string());
    let mut coverage = coverage_label(v.coverage_kind, v.entities_evaluated);
    if scoped {
        coverage.push_str(" after predicate exceptions");
    }
    let cached = if !show_backends(v) && v.backends.iter().any(|b| b.cache_hit) {
        " (cached)"
    } else {
        ""
    };
    let opaque = if v.opaque { " [opaque]" } else { "" };
    let _ = writeln!(
        out,
        "  [{}] {} (L2: {tier}, {coverage}){opaque}{cached}",
        status_label(v, scoped),
        v.rule
    );
    if v.opaque && v.backends.is_empty() {
        let _ = writeln!(
            out,
            "    opaque rule: excluded from L1, and no Back-end is configured, so nothing evaluates it"
        );
    }
    if show_backends(v) {
        for b in &v.backends {
            let _ = writeln!(out, "    backend {}", backend_line(b));
        }
        if v.opaque {
            let _ = writeln!(
                out,
                "    opaque rule: excluded from L1; the evidence is only what these Back-ends evaluated"
            );
        }
    }
    if !v.extractors.is_empty() {
        let blind: usize = v
            .extractors
            .iter()
            .filter_map(|n| report.extractors.iter().find(|e| &e.name == n))
            .map(|e| e.blind_spots.len())
            .sum();
        let _ = writeln!(
            out,
            "    extractors: {} ({blind} declared blind spot(s), see Blind spots)",
            v.extractors.join(", ")
        );
    }
    let docs_label = match &v.docs_package {
        Some(package) if !v.findings.is_empty() => format!("docs relative to ruleset {package}"),
        _ => "docs".into(),
    };
    for f in &v.findings {
        let _ = writeln!(
            out,
            "    - {}: {} ({docs_label}: {})",
            finding_location(f),
            super::finding_message(f),
            v.docs
        );
    }
    for f in &v.baselined_findings {
        let _ = writeln!(
            out,
            "    ~ baselined: {}: {}",
            finding_location(f),
            super::finding_message(f)
        );
    }
    if !v.stale_baseline_entries.is_empty() {
        let n = v.stale_baseline_entries.len();
        let _ = writeln!(
            out,
            "    ! {n} stale baseline entr{} (violation fixed): run `siv baseline prune --rule {}` (or pass --allow-stale)",
            if n == 1 { "y" } else { "ies" },
            v.rule
        );
    }
    for err in &v.errors {
        let _ = writeln!(
            out,
            "    ! ERROR ({:?}) [{}]: {}",
            err.kind, err.backend_id, err.stderr_excerpt
        );
    }
    for d in &v.disagreements {
        let _ = writeln!(
            out,
            "    ! DISAGREEMENT ({:?}): static={} vs dynamic={}",
            d.kind, d.static_status, d.dynamic_status
        );
    }
}

/// `file:line` when `line > 0`, or `file` alone when the line is unknown (0).
fn format_file_line(source_file: &str, line: usize) -> String {
    if line == 0 {
        source_file.to_string()
    } else {
        format!("{source_file}:{line}")
    }
}

/// `file:line` of a finding, `file` alone when the line is unknown (0), or the entity id.
fn finding_location(f: &Finding) -> String {
    let label = if f.source_file.is_empty() {
        f.entity_id.clone()
    } else {
        format_file_line(&f.source_file, f.line)
    };
    if f.previous_location() {
        format!("[previous] {label}")
    } else {
        label
    }
}

/// The per-Back-end lines add information only when the rule is not just its declarative Back-end.
fn show_backends(v: &InvariantVerdict) -> bool {
    !v.backends.is_empty()
        && (v.backends.len() > 1
            || v.opaque
            || v.backends
                .iter()
                .any(|b| b.l2_tier != L2Tier::DeclarativeExact))
}

fn backend_line(b: &BackendSummary) -> String {
    let cov = coverage_label(b.coverage_kind, b.entities_evaluated);
    let regime = serde_json::to_value(b.regime)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let cached = if b.cache_hit { " (cached)" } else { "" };
    format!(
        "{}: {}, regime={regime}, L2={}, {cov}{cached}",
        b.backend_id, b.status, b.l2_tier
    )
}

fn blind_spots_section(out: &mut String, report: &GuaranteeReport) {
    let backend_blind: Vec<(&InvariantVerdict, &BackendSummary)> = report
        .verdicts
        .iter()
        .flat_map(|v| v.backends.iter().map(move |b| (v, b)))
        .filter(|(_, b)| !b.blind_spots.is_empty())
        .collect();
    let extractor_blind = report.extractors.iter().any(|e| !e.blind_spots.is_empty());
    if !extractor_blind && backend_blind.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "  Blind spots (what a passing verdict does not cover):"
    );
    for e in report
        .extractors
        .iter()
        .filter(|e| !e.blind_spots.is_empty())
    {
        let affected: Vec<&str> = report
            .verdicts
            .iter()
            .filter(|v| v.extractors.contains(&e.name))
            .map(|v| v.rule.as_str())
            .collect();
        let scope = if affected.is_empty() {
            "no evaluated rule reads its facts".to_string()
        } else {
            format!("affects: {}", affected.join(", "))
        };
        let _ = writeln!(out, "    extractor {} ({scope})", e.name);
        for bs in &e.blind_spots {
            let _ = writeln!(out, "      - {bs}");
        }
    }
    for (v, b) in backend_blind {
        let _ = writeln!(out, "    backend {} (rule {})", b.backend_id, v.rule);
        for bs in &b.blind_spots {
            let _ = writeln!(out, "      - {bs}");
        }
    }
}

fn unclassified_section(out: &mut String, report: &GuaranteeReport) {
    for u in &report.unclassified {
        let loc = if u.source_file.is_empty() {
            u.entity_id.clone()
        } else {
            format_file_line(&u.source_file, u.line)
        };
        let _ = writeln!(
            out,
            "  [UNCLASSIFIED => {}] {} ({}) at {}",
            u.policy, u.source_type, u.entity_id, loc
        );
    }
}

fn dangling_section(out: &mut String, report: &GuaranteeReport) {
    if report.dangling_endpoints.is_empty() {
        return;
    }
    let label = if report.blocking_dangling_endpoints {
        "DANGLING ENDPOINT — BLOCKING"
    } else {
        "DANGLING ENDPOINT"
    };
    for d in &report.dangling_endpoints {
        let _ = writeln!(
            out,
            "  [{label}] relation '{}' ({}) references missing {} endpoint '{}'",
            d.relation,
            format_file_line(&d.source_file, d.line),
            d.role,
            d.endpoint_id
        );
    }
    if report.blocking_dangling_endpoints {
        let exit_detail = match report.exit_code {
            ExitCode::NoEvidence => "block the run (exit 2)".to_string(),
            other => format!(
                "are blocking (effective exit {} due to higher-precedence findings/errors)",
                other.as_i32()
            ),
        };
        let _ = writeln!(
            out,
            "  ! NO_EVIDENCE: {} dangling relation endpoint(s) {exit_detail}",
            report.dangling_endpoints.len()
        );
    }
}

/// Only dropped relation names a binding or metamodel spells differently are printed: an
/// extractor emitting more relations than a project binds is normal, a near-miss is a mistake.
fn unbound_section(out: &mut String, report: &GuaranteeReport) {
    for u in report
        .unbound_relations
        .iter()
        .filter(|u| u.suggestion.is_some())
    {
        let _ = writeln!(
            out,
            "  [UNBOUND RELATION] '{}' ({} fact(s), first at {}) reached no relation or `bind relation` source; did you mean '{}'?",
            u.relation,
            u.facts,
            format_file_line(&u.source_file, u.line),
            u.suggestion.as_deref().unwrap_or_default()
        );
    }
}

fn baseline_warnings_section(out: &mut String, report: &GuaranteeReport) {
    for w in &report.baseline_warnings {
        let _ = writeln!(out, "  [BASELINE WARNING] {w}");
    }
}

fn data_quality_section(out: &mut String, report: &GuaranteeReport) {
    for dq in &report.data_quality_unattributed {
        let _ = writeln!(
            out,
            "  [DATA QUALITY] {}",
            siv_runner::projector::format_dq_groups(std::slice::from_ref(dq))
        );
    }
}

fn opaque_section(out: &mut String, report: &GuaranteeReport) {
    if !report.opaque_rules.is_empty() {
        let _ = writeln!(
            out,
            "  Opaque rules (excluded from L1): {}",
            report.opaque_rules.join(", ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siv_ir::verdict::{
        ExitCode, ExtractorReport, GuaranteeReport, L1Finding, L1Report, L1Severity,
        REPORT_SCHEMA_VERSION, Regime,
    };

    fn verdict(rule: &str, status: VerdictStatus, entities: Option<usize>) -> InvariantVerdict {
        InvariantVerdict {
            rule: rule.into(),
            summary: String::new(),
            docs: "d.md".into(),
            docs_package: None,
            status,
            blocking_no_evidence: false,
            regimes_run: Vec::new(),
            skipped_regimes: Vec::new(),
            l2_tier: Some(L2Tier::DeclarativeExact),
            findings: Vec::new(),
            baselined_findings: Vec::new(),
            stale_baseline_entries: Vec::new(),
            errors: Vec::new(),
            blind_spots: Vec::new(),
            disagreements: Vec::new(),
            entities_evaluated: entities,
            coverage_kind: CoverageKind::Unknown,
            opaque: false,
            backends: Vec::new(),
            extractors: Vec::new(),
        }
    }

    fn report(verdicts: Vec<InvariantVerdict>) -> GuaranteeReport {
        GuaranteeReport {
            projection_skipped: false,
            snapshots: None,
            profile: None,
            schema_version: REPORT_SCHEMA_VERSION,
            project: "p".into(),
            total_invariants: verdicts.len(),
            passed: 0,
            failed: 0,
            errors: 0,
            no_evidence: 0,
            skipped: 0,
            baselined: 0,
            baselined_findings: 0,
            stale_baseline_entries: 0,
            opaque_rules: Vec::new(),
            l1: L1Report::not_run(),
            extractors: Vec::new(),
            unclassified: Vec::new(),
            dangling_endpoints: Vec::new(),
            blocking_dangling_endpoints: false,
            unbound_relations: Vec::new(),
            baseline_warnings: Vec::new(),
            exempted_findings: Vec::new(),
            exempted_violations: 0,
            exception_usage: Vec::new(),
            stale_exceptions: Vec::new(),
            undetermined_exception_rules: Vec::new(),
            data_quality_unattributed: Vec::new(),
            verdicts,
            exit_code: ExitCode::Pass,
        }
    }

    #[test]
    fn findings_identify_package_relative_repair_guides() {
        for (guide, package, label) in [
            (
                "./docs/fix.md",
                Some("billing"),
                "docs relative to ruleset billing",
            ),
            (
                "docs/fix.md",
                Some("access"),
                "docs relative to ruleset access",
            ),
            ("docs/fix.md", None, "docs"), // Older reports may have no package.
            ("https://example.org/fix", None, "docs"),
        ] {
            let mut v = verdict("a", VerdictStatus::Fail, Some(1));
            v.docs = guide.into();
            v.docs_package = package.map(str::to_owned);
            v.findings.push(Finding {
                rule: v.rule.clone(),
                entity_id: "a".into(),
                tuple: vec![],
                tuple_snapshots: vec![],
                fingerprint: String::new(),
                evidence: Default::default(),
                message: "incorrect".into(),
                source_file: "sample.js".into(),
                line: 2,
            });
            let text = render(&report(vec![v]));
            assert!(text.contains(&format!("({label}: {guide})")), "{text}");
        }
    }

    #[test]
    fn pass_is_annotated_when_nothing_or_an_unknown_amount_was_evaluated() {
        let text = render(&report(vec![
            verdict("a", VerdictStatus::Pass, Some(0)),
            verdict("b", VerdictStatus::Pass, None),
            verdict("c", VerdictStatus::Pass, Some(3)),
        ]));
        assert!(
            text.contains("[PASS (0 entities evaluated)] a (L2: declarative_exact, 0 entities)"),
            "{text}"
        );
        assert!(
            text.contains("[PASS (coverage unknown)] b (L2: declarative_exact, coverage unknown)"),
            "{text}"
        );
        assert!(
            text.contains("[PASS] c (L2: declarative_exact, 3 entities)"),
            "{text}"
        );
    }

    #[test]
    fn l1_is_never_shown_as_a_status_unless_it_was_computed() {
        let text = render(&report(Vec::new()));
        assert!(text.contains("L1 consistency: NOT RUN ("), "{text}");
        assert!(!text.contains("L1 consistency: PASS"), "{text}");

        let mut r = report(Vec::new());
        r.l1 = L1Report {
            status: L1State::Fail,
            cache_hit: false,
            reason: None,
            scope: Some(4),
            rules_checked: Some(2),
            findings: vec![L1Finding {
                kind: "global_unsat".into(),
                severity: L1Severity::Fail,
                subject: "rules".into(),
                message: "conflict".into(),
                unsat_core: vec!["rule:a".into(), "rule:b".into()],
            }],
        };
        let text = render(&r);
        assert!(
            text.contains("L1 consistency: FAIL, scope=4, rules=2"),
            "{text}"
        );
        assert!(text.contains("[FAIL] rules: conflict"), "{text}");
        assert!(text.contains("conflicting core: rule:a, rule:b"), "{text}");
    }

    #[test]
    fn backend_tiers_blind_spots_and_unreached_extractors_are_listed() {
        let mut v = verdict("a", VerdictStatus::Pass, Some(1));
        v.l2_tier = Some(L2Tier::Uncertified);
        v.backends = vec![
            BackendSummary {
                cache_hit: false,
                backend_id: "declarative:a".into(),
                regime: Regime::ExactStatic,
                l2_tier: L2Tier::DeclarativeExact,
                status: VerdictStatus::Pass,
                entities_evaluated: Some(1),
                coverage_kind: CoverageKind::Entities,
                blind_spots: Vec::new(),
            },
            BackendSummary {
                cache_hit: false,
                backend_id: "wasm-a".into(),
                regime: Regime::SoundyStatic,
                l2_tier: L2Tier::Uncertified,
                status: VerdictStatus::Pass,
                entities_evaluated: None,
                coverage_kind: CoverageKind::Unknown,
                blind_spots: vec!["dynamic ORM queries".into()],
            },
        ];
        let mut r = report(vec![v]);
        r.extractors = vec![ExtractorReport {
            targets: Vec::new(),
            name: "e".into(),
            package: "e".into(),
            version: "1.0.0".into(),
            entities: 0,
            relations: 0,
            blind_spots: vec!["no templates".into()],
        }];
        let text = render(&r);
        assert!(
            text.contains(
                "backend wasm-a: PASS, regime=soundy_static, L2=uncertified, coverage unknown"
            ),
            "{text}"
        );
        assert!(text.contains("backend wasm-a (rule a)"), "{text}");
        assert!(text.contains("- dynamic ORM queries"), "{text}");
        assert!(
            text.contains("extractor e (no evaluated rule reads its facts)"),
            "{text}"
        );
        assert!(text.contains("- no templates"), "{text}");
    }
}
