//! SARIF 2.1.0 rendering of the Guarantee Report (`siv run --format sarif`, ADR-011).
//!
//! The log is built with the typed structs of `serde-sarif` and serialized by `serde_json`; no
//! JSON is assembled by hand. Mapping:
//!
//! * `tool.driver.rules`: one descriptor per invariant of the run (`id` = dotted rule name),
//!   sorted by id. Unclassified entities add the `siv.unclassified` descriptor.
//! * `results`: one `error` result per finding (and one per `unclassified` entity), located by a
//!   project-relative `artifactLocation` with `uriBaseId` `%SRCROOT%`; `region.startLine` only
//!   when the line is known (`> 0`). Sorted by `(ruleId, uri, line, entity, message)`.
//!   `baselined_findings` are omitted by default (and counted in `properties.siv.summary` plus a
//!   `note` notification) unless `--include-baselined` is set, in which case they are emitted
//!   with `baselineState: "unchanged"` and an `external`/`accepted` suppression.
//! * `invocations[0].toolExecutionNotifications`: rules that are `ERROR` or `NO_EVIDENCE`
//!   (they have no finding to annotate), omitted-baseline counts, dangling endpoints, unbound
//!   relations that a binding or metamodel spells differently, and unattributed data-quality errors.
//!   `executionSuccessful` is `false` exactly when the exit code is `3`.
//! * `originalUriBaseIds["%SRCROOT%"]`: the project root as a `file:` URI.

use serde_json::{Value, json};
use serde_sarif::sarif::{
    ArtifactLocation, Invocation, Location, LogicalLocation, Message, MultiformatMessageString,
    Notification, PhysicalLocation, PropertyBag, Region, ReportingConfiguration,
    ReportingDescriptor, ReportingDescriptorReference, Result as SarifResult, ResultLevel, Run,
    Sarif, Tool, ToolComponent,
};
use siv_ir::ast::UnclassifiedPolicy;
use siv_ir::verdict::{ExitCode, Finding, GuaranteeReport, InvariantVerdict, VerdictStatus};
use std::collections::BTreeMap;
use std::path::Path;

/// Official JSON schema location of SARIF 2.1.0 (OASIS errata 01).
const EXEMPTED_SAMPLE_LIMIT: usize = 10;
const SARIF_SCHEMA: &str =
    "https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json";
const SRCROOT: &str = "%SRCROOT%";
/// Rule id of results about entities the Binder did not classify (`unclassified <type> => fail|warn`).
pub const UNCLASSIFIED_RULE_ID: &str = "siv.unclassified";

/// Renders the Guarantee Report as a pretty-printed SARIF 2.1.0 document.
///
/// When `include_baselined` is `false`, `baselined_findings` are omitted from `run.results[]`
/// (counts remain in `properties.siv.summary` and a `note` notification summarizes the omission).
pub fn render(report: &GuaranteeReport, project_root: &Path, include_baselined: bool) -> String {
    to_string(&build(report, project_root, include_baselined))
}

/// SARIF document for a run that produced no Guarantee Report at all (the project does not
/// load, an extractor failed, ...): zero results and one failed invocation carrying the error.
pub fn render_error(message: &str, exit_code: ExitCode, project_root: &Path) -> String {
    let invocation = Invocation::builder()
        .execution_successful(exit_code != ExitCode::Error)
        .exit_code(i64::from(exit_code.as_i32()))
        .exit_code_description(exit_description(exit_code))
        .tool_execution_notifications(vec![notification("error", message, None, Vec::new())])
        .build();
    let run = base_run(project_root, Vec::new(), Vec::new(), invocation, None);
    to_string(&sarif_of(run))
}

fn to_string(sarif: &Sarif) -> String {
    serde_json::to_string_pretty(sarif).expect("SARIF serializes")
}

fn sarif_of(run: Run) -> Sarif {
    Sarif::builder()
        .schema(SARIF_SCHEMA)
        .version(json!("2.1.0"))
        .runs(vec![run])
        .build()
}

fn exit_description(code: ExitCode) -> &'static str {
    match code {
        ExitCode::Pass => "PASS",
        ExitCode::Fail => "FAIL",
        ExitCode::NoEvidence => "NO_EVIDENCE",
        ExitCode::Error => "ERROR",
    }
}

fn base_run(
    project_root: &Path,
    rules: Vec<ReportingDescriptor>,
    results: Vec<SarifResult>,
    invocation: Invocation,
    properties: Option<PropertyBag>,
) -> Run {
    let driver = ToolComponent::builder()
        .name("siv")
        .version(env!("CARGO_PKG_VERSION"))
        .semantic_version(env!("CARGO_PKG_VERSION"))
        .information_uri(env!("CARGO_PKG_REPOSITORY"))
        .rules(rules)
        .build();
    let mut run = Run::builder()
        .tool(Tool::builder().driver(driver).build())
        .results(results)
        .invocations(vec![invocation])
        .build();
    if let Some(base) = srcroot_uri(project_root) {
        let mut ids = BTreeMap::new();
        ids.insert(
            SRCROOT.to_string(),
            ArtifactLocation::builder().uri(base).build(),
        );
        run.original_uri_base_ids = Some(ids);
    }
    run.properties = properties;
    run
}

/// `file:` URI of the project root with the trailing slash SARIF requires of a base URI.
fn srcroot_uri(project_root: &Path) -> Option<String> {
    let abs = project_root.canonicalize().ok()?;
    url::Url::from_directory_path(abs).ok().map(String::from)
}

fn build(report: &GuaranteeReport, project_root: &Path, include_baselined: bool) -> Sarif {
    let root = project_root.canonicalize().ok();

    // Rule descriptors, sorted by id so `ruleIndex` and the output are deterministic.
    let mut descriptors: BTreeMap<String, ReportingDescriptor> = report
        .verdicts
        .iter()
        .map(|v| (v.rule.clone(), rule_descriptor(v)))
        .collect();
    let unclassified_rule_id = if !report.unclassified.is_empty() {
        let id = pick_unclassified_rule_id(&descriptors);
        descriptors.insert(id.clone(), unclassified_descriptor(&id));
        id
    } else {
        UNCLASSIFIED_RULE_ID.to_string()
    };
    let index_of: BTreeMap<&str, i64> = descriptors
        .keys()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i as i64))
        .collect();

    // Results: finding order is made total by an explicit sort key.
    let mut keyed: Vec<(SortKey, SarifResult)> = Vec::new();
    for v in &report.verdicts {
        for f in &v.findings {
            let key = (
                v.rule.clone(),
                f.source_file.clone(),
                f.line,
                f.entity_id.clone(),
                f.message.clone(),
            );
            keyed.push((key, finding_result(v, f, root.as_deref(), &index_of)));
        }
        // Baselined violations (ADR-013) are omitted from `results[]` by default so code scanning
        // tools do not open alerts for legacy debt; `--include-baselined` opts back in.
        if include_baselined {
            for f in &v.baselined_findings {
                let key = (
                    v.rule.clone(),
                    f.source_file.clone(),
                    f.line,
                    f.entity_id.clone(),
                    f.message.clone(),
                );
                let mut r = finding_result(v, f, root.as_deref(), &index_of);
                r.baseline_state = Some(json!("unchanged"));
                r.suppressions = Some(vec![baseline_suppression(&v.rule)]);
                keyed.push((key, r));
            }
        }
    }
    for u in &report.unclassified {
        let key = (
            unclassified_rule_id.clone(),
            u.source_file.clone(),
            u.line,
            u.entity_id.clone(),
            u.source_type.clone(),
        );
        keyed.push((
            key,
            unclassified_result(u, &unclassified_rule_id, root.as_deref(), &index_of),
        ));
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let results: Vec<SarifResult> = keyed.into_iter().map(|(_, r)| r).collect();

    let invocation = Invocation::builder()
        .execution_successful(report.exit_code != ExitCode::Error)
        .exit_code(i64::from(report.exit_code.as_i32()))
        .exit_code_description(exit_description(report.exit_code))
        .tool_execution_notifications(notifications(report, &index_of, include_baselined))
        .build();

    sarif_of(base_run(
        project_root,
        descriptors.into_values().collect(),
        results,
        invocation,
        Some(run_properties(report)),
    ))
}

type SortKey = (String, String, usize, String, String);

fn bag(pairs: Vec<(&str, Value)>) -> PropertyBag {
    PropertyBag::builder()
        .additional_properties(
            pairs
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect::<BTreeMap<_, _>>(),
        )
        .build()
}

fn text(s: impl Into<String>) -> MultiformatMessageString {
    MultiformatMessageString::builder().text(s).build()
}

fn rule_descriptor(v: &InvariantVerdict) -> ReportingDescriptor {
    let summary = if v.summary.is_empty() {
        v.rule.clone()
    } else {
        v.summary.clone()
    };
    let config = ReportingConfiguration::builder()
        .level(json!("error"))
        .build();
    let mut props = vec![
        ("docs", json!(v.docs)),
        ("opaque", json!(v.opaque)),
        ("l2Tier", json!(v.l2_tier.map(|t| t.as_str()))),
    ];
    if let Some(package) = &v.docs_package {
        props.push(("docsPackage", json!(package)));
    }
    let mut d = ReportingDescriptor::builder()
        .id(v.rule.clone())
        .name(v.rule.clone())
        .short_description(text(summary))
        .default_configuration(config)
        .properties(bag(props))
        .build();
    if !v.docs.is_empty() {
        if is_http_url(&v.docs) {
            d.help_uri = Some(v.docs.clone());
        }
        d.help = Some(text(match &v.docs_package {
            Some(package) => format!("Documentation (ruleset {package}): {}", v.docs),
            None => format!("Documentation: {}", v.docs),
        }));
    }
    d
}

fn pick_unclassified_rule_id(descriptors: &BTreeMap<String, ReportingDescriptor>) -> String {
    if !descriptors.contains_key(UNCLASSIFIED_RULE_ID) {
        return UNCLASSIFIED_RULE_ID.to_string();
    }
    for n in 2.. {
        let candidate = format!("{UNCLASSIFIED_RULE_ID}.{n}");
        if !descriptors.contains_key(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

fn unclassified_descriptor(rule_id: &str) -> ReportingDescriptor {
    ReportingDescriptor::builder()
        .id(rule_id)
        .name(rule_id)
        .short_description(text(
            "Entity not classified by the Binder under `unclassified <type> => fail | warn`",
        ))
        .help(text(
            "Bind the entity's type in the project Binder, or relax the `unclassified` policy.",
        ))
        .build()
}

fn is_http_url(s: &str) -> bool {
    (s.starts_with("https://") || s.starts_with("http://"))
        && url::Url::parse(s).is_ok_and(|u| u.host().is_some())
}

fn normalize_lexical(path: &Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn format_file_line(source_file: &str, line: usize) -> String {
    if line == 0 {
        source_file.to_string()
    } else {
        format!("{source_file}:{line}")
    }
}

/// `artifactLocation` of a fact's `source_file`. Facts carry project-relative paths with `/`
/// separators (ADR-012). An absolute path under the project root is made relative (canonicalizing
/// existing files so macOS `/var` matches `/private/var`); paths outside or escaping the root
/// never claim to be under `%SRCROOT%`.
fn artifact_location(source_file: &str, root: Option<&Path>) -> ArtifactLocation {
    let normalized = source_file.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute() {
        let resolved = path
            .canonicalize()
            .unwrap_or_else(|_| normalize_lexical(path));
        if let Some(rel) = root.and_then(|r| {
            let norm_root = r.canonicalize().unwrap_or_else(|_| normalize_lexical(r));
            resolved.strip_prefix(&norm_root).ok()
        }) {
            return relative_location(&rel.to_string_lossy().replace('\\', "/"));
        }
        if let Ok(u) = url::Url::from_file_path(&resolved) {
            return ArtifactLocation::builder().uri(String::from(u)).build();
        }
        return ArtifactLocation::builder()
            .uri(resolved.to_string_lossy().replace('\\', "/"))
            .build();
    }
    let lex = normalize_lexical(path);
    if lex
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        if let Some(r) = root {
            let joined = r.join(&lex);
            let resolved = joined
                .canonicalize()
                .unwrap_or_else(|_| normalize_lexical(&joined));
            let norm_root = r.canonicalize().unwrap_or_else(|_| normalize_lexical(r));
            if let Ok(rel) = resolved.strip_prefix(&norm_root) {
                return relative_location(&rel.to_string_lossy().replace('\\', "/"));
            }
            if let Ok(u) = url::Url::from_file_path(&resolved) {
                return ArtifactLocation::builder().uri(String::from(u)).build();
            }
            return ArtifactLocation::builder()
                .uri(resolved.to_string_lossy().replace('\\', "/"))
                .build();
        }
        return ArtifactLocation::builder()
            .uri(encode_uri_segments(
                &lex.to_string_lossy().replace('\\', "/"),
            ))
            .build();
    }
    relative_location(&lex.to_string_lossy().replace('\\', "/"))
}

fn encode_uri_segments(rel: &str) -> String {
    use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
    // RFC 3986 path segment: everything outside unreserved / sub-delims / ':' / '@' is escaped.
    const SEGMENT: &AsciiSet = &CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'%')
        .add(b'<')
        .add(b'>')
        .add(b'?')
        .add(b'[')
        .add(b'\\')
        .add(b']')
        .add(b'^')
        .add(b'`')
        .add(b'{')
        .add(b'|')
        .add(b'}');
    let segments: Vec<String> = rel
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(|s| utf8_percent_encode(s, SEGMENT).to_string())
        .collect();
    if segments.is_empty() {
        ".".to_string()
    } else {
        segments.join("/")
    }
}

fn relative_location(rel: &str) -> ArtifactLocation {
    ArtifactLocation::builder()
        .uri(encode_uri_segments(rel))
        .uri_base_id(SRCROOT)
        .build()
}

fn location(source_file: &str, line: usize, entity_id: &str, root: Option<&Path>) -> Location {
    let mut loc = Location::builder().build();
    if !source_file.is_empty() {
        let mut phys = PhysicalLocation::builder()
            .artifact_location(artifact_location(source_file, root))
            .build();
        if line > 0 {
            phys.region = Some(Region::builder().start_line(line as i64).build());
        }
        loc.physical_location = Some(phys);
    }
    if !entity_id.is_empty() {
        loc.logical_locations = Some(vec![
            LogicalLocation::builder()
                .fully_qualified_name(entity_id)
                .kind("entity")
                .build(),
        ]);
    }
    loc
}

/// Per-finding `partialFingerprints`: the line-independent ADR-013 violation fingerprint, so
/// code scanning tracks a violation across line shifts and file moves.
fn partial_fingerprints(
    _verdict: &InvariantVerdict,
    finding: &Finding,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if !finding.fingerprint.is_empty() {
        map.insert("sivViolation/v2".to_string(), finding.fingerprint.clone());
    }
    map
}

/// The suppression of a baselined result: accepted in `siv/baselines/<rule>.json`.
fn baseline_suppression(rule: &str) -> serde_sarif::sarif::Suppression {
    serde_sarif::sarif::Suppression::builder()
        .kind(json!("external"))
        .status(json!("accepted"))
        .justification(format!(
            "recorded in the monotonic baseline siv/baselines/{rule}.json (ADR-013)"
        ))
        .build()
}

fn finding_result(
    v: &InvariantVerdict,
    f: &Finding,
    root: Option<&Path>,
    index_of: &BTreeMap<&str, i64>,
) -> SarifResult {
    // A former path may have disappeared or been reused. Keep historical
    // coordinates as evidence, never as a physical annotation on HEAD.
    let loc = if f.previous_location() {
        location("", 0, &f.entity_id, root)
    } else {
        location(&f.source_file, f.line, &f.entity_id, root)
    };
    let mut r = SarifResult::builder()
        .rule_id(v.rule.clone())
        .level(ResultLevel::Error)
        .message(
            Message::builder()
                .text(super::finding_message(f).into_owned())
                .build(),
        )
        .locations(vec![loc])
        .build();
    if !f.tuple_snapshots.is_empty() {
        let mut evidence = vec![("siv.tupleSnapshots", json!(f.tuple_snapshots))];
        if f.previous_location() {
            evidence.push((
                "siv.previousLocation",
                json!({"sourceFile": f.source_file, "line": f.line}),
            ));
        }
        r.properties = Some(bag(evidence));
    }
    r.rule_index = index_of.get(v.rule.as_str()).copied();
    let fingerprints = partial_fingerprints(v, f);
    if !fingerprints.is_empty() {
        r.partial_fingerprints = Some(fingerprints);
    }
    r
}

fn unclassified_result(
    u: &siv_ir::verdict::UnclassifiedFinding,
    rule_id: &str,
    root: Option<&Path>,
    index_of: &BTreeMap<&str, i64>,
) -> SarifResult {
    let level = match u.policy {
        UnclassifiedPolicy::Fail => ResultLevel::Error,
        _ => ResultLevel::Warning,
    };
    let mut r = SarifResult::builder()
        .rule_id(rule_id)
        .level(level)
        .message(
            Message::builder()
                .text(format!(
                    "Entity '{}' of type '{}' is not classified by any Binder binding (unclassified => {})",
                    u.entity_id, u.source_type, u.policy
                ))
                .build(),
        )
        .locations(vec![location(&u.source_file, u.line, &u.entity_id, root)])
        .build();
    r.rule_index = index_of.get(rule_id).copied();
    let mut fingerprints = BTreeMap::new();
    let mut preimage = Vec::new();
    for part in [
        UNCLASSIFIED_RULE_ID,
        u.source_type.as_str(),
        u.entity_id.as_str(),
    ] {
        let bytes = part.as_bytes();
        preimage.extend_from_slice(bytes.len().to_string().as_bytes());
        preimage.push(b':');
        preimage.extend_from_slice(bytes);
        preimage.push(b'\n');
    }
    fingerprints.insert(
        "sivUnclassified/v1".to_string(),
        format!("sha256:{}", siv_store::sha256_hex(&preimage)),
    );
    r.partial_fingerprints = Some(fingerprints);
    r
}

fn notification(
    level: &str,
    message: &str,
    rule: Option<(&str, Option<i64>)>,
    props: Vec<(&str, Value)>,
) -> Notification {
    let mut n = Notification::builder()
        .level(json!(level))
        .message(Message::builder().text(message).build())
        .build();
    if let Some((id, index)) = rule {
        let mut reference = ReportingDescriptorReference::builder().id(id).build();
        reference.index = index;
        n.associated_rule = Some(reference);
    }
    if !props.is_empty() {
        n.properties = Some(bag(props));
    }
    n
}

fn notifications(
    report: &GuaranteeReport,
    index_of: &BTreeMap<&str, i64>,
    include_baselined: bool,
) -> Vec<Notification> {
    let mut out = Vec::new();
    let omitted_baselined: usize = report
        .verdicts
        .iter()
        .map(|v| v.baselined_findings.len())
        .sum();
    if !include_baselined && omitted_baselined > 0 {
        out.push(notification(
            "note",
            &format!(
                "{omitted_baselined} baselined finding{} omitted from results[] (pass `--include-baselined` to emit them as suppressed results)",
                if omitted_baselined == 1 { "" } else { "s" }
            ),
            None,
            vec![
                ("kind", json!("baselined_omitted")),
                ("count", json!(omitted_baselined)),
            ],
        ));
    }
    if !report.exempted_findings.is_empty() {
        let count = report.exempted_findings.len();
        let shown = count.min(EXEMPTED_SAMPLE_LIMIT);
        let message = if shown == count {
            format!("{count} exempted finding(s)")
        } else {
            format!(
                "{count} exempted findings (showing {shown}; use --format json for the full list)"
            )
        };
        out.push(notification(
            "note",
            &message,
            None,
            vec![
                ("kind", json!("exempted_findings")),
                ("count", json!(count)),
                ("findings", json!(report.exempted_findings[..shown])),
            ],
        ));
    }
    for usage in report.exception_usage.iter().filter(|entry| entry.inactive) {
        out.push(notification(
            "warning",
            &format!(
                "{}: inactive rule, exception '{}' has no effect",
                usage.rule, usage.name
            ),
            None,
            vec![
                ("kind", json!("inactive_exception")),
                ("name", json!(usage.name)),
                ("rule", json!(usage.rule)),
            ],
        ));
    }
    for rule in &report.undetermined_exception_rules {
        out.push(notification(
            "warning",
            &format!("{rule}: exception usage undetermined (inconclusive evaluation)"),
            Some((rule, index_of.get(rule.as_str()).copied())),
            vec![("kind", json!("undetermined_exception_usage"))],
        ));
    }
    for exception in &report.stale_exceptions {
        let rule = exception.rule.as_str();
        out.push(notification(
            "error",
            &format!("{rule}: stale exception '{}'", exception.name),
            Some((rule, index_of.get(rule).copied())),
            vec![
                ("kind", json!("stale_exception")),
                ("name", json!(exception.name)),
            ],
        ));
    }
    for v in &report.verdicts {
        let rule = Some((v.rule.as_str(), index_of.get(v.rule.as_str()).copied()));
        match v.status {
            VerdictStatus::Error => {
                if v.errors.is_empty() {
                    out.push(notification(
                        "error",
                        &format!("{}: ERROR", v.rule),
                        rule,
                        vec![("status", json!("ERROR"))],
                    ));
                }
                for e in &v.errors {
                    out.push(notification(
                        "error",
                        &format!(
                            "{}: ERROR ({}) [{}]: {}",
                            v.rule,
                            serde_json::to_value(e.kind)
                                .ok()
                                .and_then(|k| k.as_str().map(str::to_string))
                                .unwrap_or_default(),
                            e.backend_id,
                            e.stderr_excerpt
                        ),
                        rule,
                        vec![("status", json!("ERROR")), ("backend", json!(e.backend_id))],
                    ));
                }
            }
            VerdictStatus::NoEvidence => {
                let reason = if v.opaque && v.backends.is_empty() {
                    "opaque rule with no configured Back-end: nothing evaluates it"
                } else {
                    "a Back-end reported no evidence"
                };
                // A blocking NO_EVIDENCE fails the gate (exit 2), so it is an error.
                let level = if v.blocking_no_evidence {
                    "error"
                } else {
                    "warning"
                };
                out.push(notification(
                    level,
                    &format!("{}: NO_EVIDENCE: {reason}", v.rule),
                    rule,
                    vec![
                        ("status", json!("NO_EVIDENCE")),
                        ("blocking", json!(v.blocking_no_evidence)),
                    ],
                ));
            }
            _ => {}
        }
        // Stale baseline entries fail the rule without a finding to point at (ADR-013), so they
        // are reported here; with --allow-stale they do not fail the run and are a warning.
        if !v.stale_baseline_entries.is_empty() {
            let level = if v.status == VerdictStatus::Fail {
                "error"
            } else {
                "warning"
            };
            out.push(notification(
                level,
                &format!(
                    "{}: {} stale baseline entr{} (violation fixed): run `siv baseline prune --rule {}`",
                    v.rule,
                    v.stale_baseline_entries.len(),
                    if v.stale_baseline_entries.len() == 1 { "y" } else { "ies" },
                    v.rule
                ),
                rule,
                vec![(
                    "staleFingerprints",
                    json!(
                        v.stale_baseline_entries
                            .iter()
                            .map(|e| e.fingerprint.as_str())
                            .collect::<Vec<_>>()
                    ),
                )],
            ));
        }
    }
    let dangling_level = if report.blocking_dangling_endpoints {
        "error"
    } else {
        "warning"
    };
    let dangling_suffix = if report.blocking_dangling_endpoints {
        " (blocking NO_EVIDENCE)"
    } else {
        ""
    };
    for d in &report.dangling_endpoints {
        out.push(notification(
            dangling_level,
            &format!(
                "relation '{}' ({}) references missing {} endpoint '{}'{dangling_suffix}",
                d.relation,
                format_file_line(&d.source_file, d.line),
                d.role,
                d.endpoint_id
            ),
            None,
            vec![
                ("kind", json!("dangling_endpoint")),
                ("blocking", json!(report.blocking_dangling_endpoints)),
            ],
        ));
    }
    for u in report
        .unbound_relations
        .iter()
        .filter(|u| u.suggestion.is_some())
    {
        out.push(notification(
            "warning",
            &format!(
                "relation '{}' ({} fact(s), first at {}) reached no relation or `bind relation` source; did you mean '{}'?",
                u.relation,
                u.facts,
                format_file_line(&u.source_file, u.line),
                u.suggestion.as_deref().unwrap_or_default()
            ),
            None,
            vec![
                ("kind", json!("unbound_relation")),
                ("relation", json!(u.relation)),
                ("facts", json!(u.facts)),
            ],
        ));
    }
    for warning in &report.baseline_warnings {
        out.push(notification(
            "warning",
            warning,
            None,
            vec![("kind", json!("baseline_warning"))],
        ));
    }
    for dq in &report.data_quality_unattributed {
        out.push(notification(
            "error",
            &format!(
                "data quality: {}",
                siv_runner::projector::format_dq_groups(std::slice::from_ref(dq))
            ),
            None,
            vec![("kind", json!("data_quality"))],
        ));
    }
    match report.l1.status {
        siv_ir::verdict::L1State::Error => {
            out.push(notification(
                "error",
                &format!(
                    "L1 consistency analysis did not finish: {}",
                    report
                        .l1
                        .reason
                        .clone()
                        .unwrap_or_else(|| "solver answered unknown".into())
                ),
                None,
                vec![("kind", json!("l1"))],
            ));
        }
        siv_ir::verdict::L1State::Fail => {
            if report.l1.findings.is_empty() {
                out.push(notification(
                    "error",
                    "L1 consistency analysis failed",
                    None,
                    vec![("kind", json!("l1"))],
                ));
            } else {
                for f in &report.l1.findings {
                    let level = match f.severity {
                        siv_ir::verdict::L1Severity::Warn => "warning",
                        siv_ir::verdict::L1Severity::Fail | siv_ir::verdict::L1Severity::Error => {
                            "error"
                        }
                    };
                    let mut msg = format!("L1 {}: {}", f.subject, f.message);
                    if !f.unsat_core.is_empty() {
                        msg.push_str(&format!(" (conflicting core: {})", f.unsat_core.join(", ")));
                    }
                    out.push(notification(level, &msg, None, vec![("kind", json!("l1"))]));
                }
            }
        }
        _ => {}
    }
    out
}

/// What a passing run does not guarantee, for consumers that read only the SARIF log: totals,
/// L1 status and the declared blind spots of every extractor that ran.
fn run_properties(report: &GuaranteeReport) -> PropertyBag {
    bag(vec![(
        "siv",
        json!({
            "reportSchemaVersion": report.schema_version,
            "project": report.project,
            "summary": {
                "total": report.total_invariants,
                "passed": report.passed,
                "failed": report.failed,
                "errors": report.errors,
                "noEvidence": report.no_evidence,
                "skipped": report.skipped,
                "baselined": report.baselined,
                "baselinedFindings": report.baselined_findings,
                "staleBaselineEntries": report.stale_baseline_entries,
                "exemptedFindings": report.exempted_findings.len(),
                "exemptedViolations": report.exempted_violations,
                "staleExceptions": report.stale_exceptions.len(),
                "unclassified": report.unclassified.len(),
                "danglingEndpoints": report.dangling_endpoints.len(),
                "blockingDanglingEndpoints": report.blocking_dangling_endpoints,
            },
            "l1": {
                "status": report.l1.status,
                "cacheHit": report.l1.cache_hit,
                "reason": report.l1.reason,
                "scope": report.l1.scope,
                "rulesChecked": report.l1.rules_checked,
                "findings": report.l1.findings,
            },
            "projectionSkipped": report.projection_skipped,
            "cachedBackends": report.verdicts.iter().flat_map(|v| {
                v.backends.iter().filter(|b| b.cache_hit).map(move |b| json!({
                    "rule": v.rule, "backendId": b.backend_id,
                }))
            }).collect::<Vec<_>>(),
            "opaqueRules": report.opaque_rules,
            "extractors": report.extractors.iter().map(|e| json!({
                "name": e.name,
                "version": e.version,
                "blindSpots": e.blind_spots,
                "targets": e.targets,
            })).collect::<Vec<_>>(),
        }),
    )])
}

#[cfg(test)]
mod tests {
    use super::*;
    use siv_ir::verdict::{
        ExitCode, GuaranteeReport, InvariantVerdict, L1Report, REPORT_SCHEMA_VERSION,
    };

    fn loc(source_file: &str, root: Option<&Path>) -> (String, Option<String>) {
        let l = artifact_location(source_file, root);
        (l.uri.unwrap(), l.uri_base_id)
    }

    #[test]
    fn relative_paths_are_percent_encoded_and_use_the_srcroot_base() {
        assert_eq!(
            loc("app/billing.py", None),
            ("app/billing.py".into(), Some("%SRCROOT%".into()))
        );
        assert_eq!(loc("./a b/c#d.py", None).0, "a%20b/c%23d.py");
        assert_eq!(loc("win\\dir\\f.py", None).0, "win/dir/f.py");
        assert_eq!(loc("é/ü.py", None).0, "%C3%A9/%C3%BC.py");
    }

    #[test]
    fn absolute_paths_are_made_relative_only_inside_the_project_root() {
        let root = Path::new("/work/proj");
        assert_eq!(
            loc("/work/proj/src/a.py", Some(root)),
            ("src/a.py".into(), Some("%SRCROOT%".into()))
        );
        // Outside the root: its own file URI, never claimed to be under %SRCROOT%.
        assert_eq!(
            loc("/elsewhere/a.py", Some(root)),
            ("file:///elsewhere/a.py".into(), None)
        );
    }

    fn verdict(rule: &str) -> InvariantVerdict {
        InvariantVerdict {
            rule: rule.into(),
            summary: String::new(),
            docs: String::new(),
            docs_package: None,
            status: VerdictStatus::Pass,
            blocking_no_evidence: false,
            regimes_run: Vec::new(),
            skipped_regimes: Vec::new(),
            l2_tier: None,
            findings: Vec::new(),
            baselined_findings: Vec::new(),
            stale_baseline_entries: Vec::new(),
            errors: Vec::new(),
            blind_spots: Vec::new(),
            disagreements: Vec::new(),
            entities_evaluated: Some(1),
            coverage_kind: siv_ir::verdict::CoverageKind::Entities,
            opaque: false,
            backends: Vec::new(),
            extractors: Vec::new(),
        }
    }

    fn report(verdicts: Vec<InvariantVerdict>, exit_code: ExitCode) -> GuaranteeReport {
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
            exit_code,
        }
    }

    #[test]
    fn rules_without_summary_fall_back_to_their_name_and_only_urls_become_help_uris() {
        let mut v = verdict("a.b");
        v.docs = "docs/a.md".into();
        let d = rule_descriptor(&v);
        assert_eq!(d.short_description.unwrap().text, "a.b");
        assert!(d.help_uri.is_none());
        v.docs = "https://example.org/a".into();
        assert_eq!(
            rule_descriptor(&v).help_uri.as_deref(),
            Some("https://example.org/a")
        );
        // SARIF only accepts web help links. Other non-package references
        // (for example mailto: and UNC paths) must also be omitted.
        for docs in ["mailto:team@example.org", "urn:policy:fix", r"\\host\guide"] {
            v.docs = docs.into();
            assert!(rule_descriptor(&v).help_uri.is_none());
        }
        assert!(!is_http_url("https://"));
        assert!(!is_http_url("javascript:alert(1)"));
    }

    #[test]
    fn findings_are_ordered_by_rule_location_and_entity_not_by_discovery_order() {
        let finding = |file: &str, line: usize, id: &str| Finding {
            evidence: Default::default(),
            rule: "r".into(),
            entity_id: id.into(),
            tuple: Vec::new(),
            tuple_snapshots: Vec::new(),
            fingerprint: String::new(),
            message: "m".into(),
            source_file: file.into(),
            line,
        };
        let mut v = verdict("r");
        v.status = VerdictStatus::Fail;
        v.findings = vec![
            finding("b.py", 2, "e3"),
            finding("a.py", 9, "e2"),
            finding("a.py", 1, "e1"),
        ];
        let doc = serde_json::to_value(build(
            &report(vec![v], ExitCode::Fail),
            Path::new("."),
            false,
        ))
        .unwrap();
        let uris: Vec<(String, Option<i64>)> = doc["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let p = &r["locations"][0]["physicalLocation"];
                (
                    p["artifactLocation"]["uri"].as_str().unwrap().to_string(),
                    p["region"]["startLine"].as_i64(),
                )
            })
            .collect();
        assert_eq!(
            uris,
            [
                ("a.py".into(), Some(1)),
                ("a.py".into(), Some(9)),
                ("b.py".into(), Some(2))
            ]
        );
    }

    #[test]
    fn mixed_temporal_tuple_locates_only_current_subjects_on_the_checked_out_tree() {
        use siv_ir::verdict::SubjectSnapshot::{Current, Previous};
        for (snapshots, previous) in [
            (vec![Previous, Current], true),
            (vec![Current, Previous], false),
        ] {
            let mut v = verdict("r");
            v.status = VerdictStatus::Fail;
            v.findings =
                vec![serde_json::from_value(json!({
                "rule":"r", "entity_id":"ent", "tuple":["ent","second"],
                "tuple_snapshots":snapshots,"message":"m", "source_file":"reused.py","line":27
            })).unwrap()];
            let report = report(vec![v], ExitCode::Fail);
            let human = crate::report::human::render(&report);
            assert!(human.contains("reused.py:27"));
            assert_eq!(
                human.contains("[previous] reused.py:27"),
                previous,
                "{human}"
            );
            let json = serde_json::to_value(&report).unwrap();
            assert_eq!(
                json["verdicts"][0]["findings"][0]["tuple_snapshots"],
                json!(snapshots)
            );
            let doc = serde_json::to_value(build(&report, Path::new("."), false)).unwrap();
            let result = &doc["runs"][0]["results"][0];
            let loc = &result["locations"][0];
            assert_eq!(loc["logicalLocations"][0]["fullyQualifiedName"], "ent");
            assert_eq!(loc.get("physicalLocation").is_none(), previous);
            assert_eq!(result["properties"]["siv.tupleSnapshots"], json!(snapshots));
            if previous {
                assert_eq!(
                    result["properties"]["siv.previousLocation"],
                    json!({"sourceFile":"reused.py", "line":27})
                );
            } else {
                assert_eq!(loc["physicalLocation"]["region"]["startLine"], 27);
            }
        }
    }

    #[test]
    fn a_finding_without_a_source_file_keeps_its_entity_as_a_logical_location_only() {
        let mut v = verdict("r");
        v.status = VerdictStatus::Fail;
        v.findings = vec![Finding {
            evidence: Default::default(),
            rule: "r".into(),
            entity_id: "ent".into(),
            tuple: Vec::new(),
            tuple_snapshots: Vec::new(),
            fingerprint: String::new(),
            message: "m".into(),
            source_file: String::new(),
            line: 0,
        }];
        let doc = serde_json::to_value(build(
            &report(vec![v], ExitCode::Fail),
            Path::new("."),
            false,
        ))
        .unwrap();
        let l = &doc["runs"][0]["results"][0]["locations"][0];
        assert!(l.get("physicalLocation").is_none());
        assert_eq!(l["logicalLocations"][0]["fullyQualifiedName"], "ent");
    }

    #[test]
    fn exceptions_are_diagnostics_distinct_from_baselines() {
        let mut rule = verdict("a.b");
        rule.status = VerdictStatus::Fail;
        let mut report = report(vec![rule], ExitCode::Fail);
        report
            .exempted_findings
            .push(siv_ir::verdict::ExemptedFinding {
                backend_id: "native".into(),
                finding: Finding {
                    evidence: Default::default(),
                    rule: "a.b".into(),
                    entity_id: "item".into(),
                    tuple: Vec::new(),
                    tuple_snapshots: Vec::new(),
                    fingerprint: "sha256:01".into(),
                    message: "Violation".into(),
                    source_file: "data.txt".into(),
                    line: 1,
                },
                exceptions: vec!["accepted".into()],
            });
        report
            .stale_exceptions
            .push(siv_ir::verdict::StaleException {
                rule: "a.b".into(),
                name: "outdated".into(),
            });

        let doc: Value = serde_json::from_str(&render(&report, Path::new("."), false)).unwrap();
        let run = &doc["runs"][0];
        assert!(run["results"].as_array().unwrap().is_empty());
        let notes = &run["invocations"][0]["toolExecutionNotifications"];
        let exempted = &notes[0]["properties"];
        assert_eq!(exempted["kind"], "exempted_findings");
        assert_eq!(exempted["findings"][0]["exceptions"][0], "accepted");
        let stale = &notes[1];
        assert_eq!(stale["level"], "error");
        assert_eq!(stale["properties"]["kind"], "stale_exception");
        assert_eq!(stale["properties"]["name"], "outdated");

        report.exempted_findings = vec![report.exempted_findings[0].clone(); 25];
        let doc: Value = serde_json::from_str(&render(&report, Path::new("."), false)).unwrap();
        let note = &doc["runs"][0]["invocations"][0]["toolExecutionNotifications"][0]["properties"];
        assert_eq!(note["count"], 25);
        assert_eq!(
            note["findings"].as_array().unwrap().len(),
            EXEMPTED_SAMPLE_LIMIT
        );
    }

    #[test]
    fn fingerprints_baselined_results_and_stale_entries_are_reported() {
        let finding = |id: &str, fp: &str| Finding {
            evidence: Default::default(),
            rule: "r".into(),
            entity_id: id.into(),
            tuple: vec![id.into()],
            tuple_snapshots: Vec::new(),
            fingerprint: fp.into(),
            message: "m".into(),
            source_file: "a.py".into(),
            line: 3,
        };
        let mut v = verdict("r");
        v.status = VerdictStatus::Fail;
        v.findings = vec![finding("new", "sha256:01")];
        v.baselined_findings = vec![finding("old", "sha256:02")];
        v.stale_baseline_entries = vec![siv_ir::verdict::BaselineEntry {
            fingerprint: "sha256:03".into(),
            tuple: vec!["gone".into()],
            source_hint: None,
            extra: BTreeMap::new(),
        }];
        let mut rep = report(vec![v], ExitCode::Fail);
        rep.baselined = 1;
        rep.baselined_findings = 1;

        // Default: baselined findings are omitted from results[] and noted in invocations.
        let doc_default = serde_json::to_value(build(&rep, Path::new("."), false)).unwrap();
        let results = doc_default["runs"][0]["results"].as_array().unwrap();
        assert_eq!(results.len(), 1, "{doc_default}");
        assert_eq!(
            results[0]["partialFingerprints"]["sivViolation/v2"],
            "sha256:01"
        );
        assert!(
            results[0].get("baselineState").is_none() && results[0].get("suppressions").is_none()
        );
        let summary = &doc_default["runs"][0]["properties"]["siv"]["summary"];
        assert_eq!(summary["baselined"], 1);
        assert_eq!(summary["baselinedFindings"], 1);
        let notes = doc_default["runs"][0]["invocations"][0]["toolExecutionNotifications"]
            .as_array()
            .unwrap();
        let omitted = notes
            .iter()
            .find(|n| n["properties"]["kind"] == "baselined_omitted")
            .unwrap_or_else(|| panic!("no baselined_omitted notification: {doc_default}"));
        assert_eq!(omitted["level"], "note");
        assert_eq!(omitted["properties"]["count"], 1);
        assert!(
            omitted["message"]["text"]
                .as_str()
                .unwrap()
                .contains("--include-baselined"),
            "{omitted}"
        );
        let stale = notes
            .iter()
            .find(|n| {
                n["message"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("stale baseline")
            })
            .unwrap_or_else(|| panic!("no stale notification: {doc_default}"));
        assert_eq!(stale["level"], "error");
        assert_eq!(stale["properties"]["staleFingerprints"][0], "sha256:03");

        // With --include-baselined: baselined findings appear as unchanged + accepted suppressions.
        let doc = serde_json::to_value(build(&rep, Path::new("."), true)).unwrap();
        let results = doc["runs"][0]["results"].as_array().unwrap();
        assert_eq!(results.len(), 2, "{doc}");
        let by_fp = |fp: &str| {
            results
                .iter()
                .find(|r| r["partialFingerprints"]["sivViolation/v2"] == fp)
                .unwrap_or_else(|| panic!("no result with {fp}: {doc}"))
        };
        let new = by_fp("sha256:01");
        assert!(new.get("baselineState").is_none() && new.get("suppressions").is_none());
        let old = by_fp("sha256:02");
        assert_eq!(old["baselineState"], "unchanged");
        assert_eq!(old["suppressions"][0]["kind"], "external");
        assert_eq!(old["suppressions"][0]["status"], "accepted");
        let notes = doc["runs"][0]["invocations"][0]["toolExecutionNotifications"]
            .as_array()
            .unwrap();
        assert!(
            notes
                .iter()
                .all(|n| n["properties"]["kind"] != "baselined_omitted"),
            "{notes:?}"
        );
    }

    #[test]
    fn render_error_marks_fail_as_execution_successful_and_error_as_false() {
        let fail: Value =
            serde_json::from_str(&render_error("conflict", ExitCode::Fail, Path::new(".")))
                .unwrap();
        assert_eq!(
            fail["runs"][0]["invocations"][0]["executionSuccessful"],
            true
        );
        assert_eq!(fail["runs"][0]["invocations"][0]["exitCode"], 1);
        let err: Value =
            serde_json::from_str(&render_error("boom", ExitCode::Error, Path::new("."))).unwrap();
        assert_eq!(
            err["runs"][0]["invocations"][0]["executionSuccessful"],
            false
        );
        assert_eq!(err["runs"][0]["invocations"][0]["exitCode"], 3);
    }

    #[test]
    fn paths_escaping_root_dot_paths_and_collisions_are_handled_safely() {
        let root = Path::new("/work/proj");
        assert_eq!(loc(".", None), (".".into(), Some("%SRCROOT%".into())));
        assert_eq!(loc("./", None), (".".into(), Some("%SRCROOT%".into())));
        assert_eq!(
            loc("a/../b.py", None),
            ("b.py".into(), Some("%SRCROOT%".into()))
        );
        assert_eq!(
            loc("../outside.py", Some(root)),
            ("file:///work/outside.py".into(), None)
        );
        assert_eq!(
            loc("/work/proj/../outside.py", Some(root)),
            ("file:///work/outside.py".into(), None)
        );

        let mut r = report(vec![verdict(UNCLASSIFIED_RULE_ID)], ExitCode::NoEvidence);
        r.unclassified.push(siv_ir::verdict::UnclassifiedFinding {
            source_type: "raw.X".into(),
            entity_id: "x:1".into(),
            policy: UnclassifiedPolicy::Fail,
            source_file: "x.py".into(),
            line: 2,
        });
        let doc = serde_json::to_value(build(&r, Path::new("."), false)).unwrap();
        let rules = doc["runs"][0]["tool"]["driver"]["rules"]
            .as_array()
            .unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0]["id"], UNCLASSIFIED_RULE_ID);
        assert_eq!(rules[1]["id"], "siv.unclassified.2");
        let res = &doc["runs"][0]["results"][0];
        assert_eq!(res["ruleId"], "siv.unclassified.2");
        assert!(
            res["partialFingerprints"]["sivUnclassified/v1"]
                .as_str()
                .unwrap()
                .starts_with("sha256:")
        );
    }
}
