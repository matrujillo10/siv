use crate::baseline::{fingerprint, violation_ids};
use crate::declarative::DeclarativeEvaluation;
use crate::error::Result;
use crate::evidence::{EvidenceBackend, RunEvidence};
use rusqlite::Connection;
use siv_ir::ast::ExceptionsDecl;
use siv_ir::verdict::{
    BackendVerdict, ExceptionKind, ExceptionUsage, ExemptedFinding, StaleException, VerdictStatus,
};
use siv_solver::MergedModel;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

type ExceptionNames = BTreeSet<String>;

struct Declaration {
    kind: ExceptionKind,
    line: usize,
}

#[derive(Default)]
pub(crate) struct ExceptionSummary {
    pub usage: Vec<ExceptionUsage>,
    pub undetermined_rules: Vec<String>,
    pub stale: Vec<StaleException>,
}

/// Tracks raw matches before effective failures pass to the baseline ratchet.
#[derive(Default)]
pub(crate) struct Exceptions {
    declared: BTreeMap<String, BTreeMap<String, Declaration>>,
    inactive_rules: BTreeSet<String>,
    nonempty_domains: BTreeSet<String>,
    by_fingerprint: BTreeMap<String, BTreeMap<String, ExceptionNames>>,
    pub(crate) exempted: Vec<ExemptedFinding>,
}

impl Exceptions {
    pub(crate) fn new(merged: &MergedModel, exceptions: Option<&ExceptionsDecl>) -> Self {
        let mut tracker = Self::default();
        for e in &merged.exceptions {
            tracker
                .declared
                .entry(e.rule_name.clone())
                .or_default()
                .insert(
                    e.id.clone(),
                    Declaration {
                        kind: ExceptionKind::Predicate,
                        line: e.line,
                    },
                );
        }
        for e in &merged.inactive_exceptions {
            tracker.inactive_rules.insert(e.rule_name.clone());
            tracker
                .declared
                .entry(e.rule_name.clone())
                .or_default()
                .insert(
                    e.id.clone(),
                    Declaration {
                        kind: if e.fingerprint {
                            ExceptionKind::Fingerprint
                        } else {
                            ExceptionKind::Predicate
                        },
                        line: e.line,
                    },
                );
        }
        if let Some(exceptions) = exceptions {
            for item in &exceptions.items {
                if let (Some(id), Some(fingerprint)) = (&item.name, &item.fingerprint) {
                    let rule = item.rule.as_dotted();
                    if tracker.inactive_rules.contains(&rule) {
                        continue;
                    }
                    tracker.declared.entry(rule.clone()).or_default().insert(
                        id.clone(),
                        Declaration {
                            kind: ExceptionKind::Fingerprint,
                            line: item.span.line,
                        },
                    );
                    tracker
                        .by_fingerprint
                        .entry(rule)
                        .or_default()
                        .entry(fingerprint.to_ascii_lowercase())
                        .or_default()
                        .insert(id.clone());
                }
            }
        }
        tracker
    }

    pub(crate) fn matches_fingerprint(&self, rule: &str, id: &str) -> bool {
        self.by_fingerprint
            .get(rule)
            .is_some_and(|entries| entries.contains_key(id))
    }

    pub(crate) fn declarative(
        &mut self,
        conn: &Connection,
        evidence: Option<&mut RunEvidence>,
        merged: &MergedModel,
        result: DeclarativeEvaluation,
    ) -> Result<(BackendVerdict, EntityExemptions)> {
        if result.raw_domain_nonempty {
            self.nonempty_domains.insert(result.raw.rule.clone());
        }
        let typed: Vec<ExceptionNames> = result
            .matched
            .into_iter()
            .map(|matches| {
                matches
                    .into_iter()
                    .map(|idx| merged.exceptions[idx].id.clone())
                    .collect()
            })
            .collect();
        let mut entities = EntityExemptions::default();
        // A custom finding's first entity is insufficient to distinguish its tuple. Reuse the
        // typed declaration only when every raw declarative violation for that entity is exempt.
        if typed.iter().any(|names| !names.is_empty()) {
            for (finding, names) in result.raw.findings.iter().zip(&typed) {
                let entry = entities
                    .0
                    .entry(finding.entity_id.clone())
                    .or_insert_with(|| Some(ExceptionNames::new()));
                if names.is_empty() {
                    *entry = None;
                } else if let Some(matches) = entry {
                    matches.extend(names.iter().cloned());
                }
            }
        }
        let backend = EvidenceBackend::Declarative {
            enumerable_domain: result.enumerable_domain,
        };
        let verdict = self.finish(conn, evidence, result.raw, backend, typed)?;
        Ok((verdict, entities))
    }

    pub(crate) fn external(
        &mut self,
        conn: &Connection,
        evidence: Option<&mut RunEvidence>,
        raw: BackendVerdict,
        entities: &EntityExemptions,
    ) -> Result<BackendVerdict> {
        let matched = raw
            .findings
            .iter()
            .map(|finding| {
                entities
                    .0
                    .get(&finding.entity_id)
                    .and_then(Option::as_ref)
                    .cloned()
                    .unwrap_or_default()
            })
            .collect();
        self.finish(conn, evidence, raw, EvidenceBackend::External, matched)
    }

    fn finish(
        &mut self,
        conn: &Connection,
        evidence: Option<&mut RunEvidence>,
        mut verdict: BackendVerdict,
        backend: EvidenceBackend,
        mut matched: Vec<ExceptionNames>,
    ) -> Result<BackendVerdict> {
        let fingerprint_exceptions = self.by_fingerprint.get(&verdict.rule);
        for (finding, names) in verdict.findings.iter_mut().zip(&mut matched) {
            finding.fingerprint = fingerprint(&verdict.rule, &violation_ids(finding));
            if let Some(fingerprint_matches) =
                fingerprint_exceptions.and_then(|entries| entries.get(&finding.fingerprint))
            {
                names.extend(fingerprint_matches.iter().cloned());
            }
        }
        if let Some(evidence) = evidence {
            evidence.record(
                conn,
                &verdict,
                backend,
                verdict
                    .findings
                    .iter()
                    .zip(&matched)
                    .map(|(finding, names)| (finding, !names.is_empty())),
            )?;
        }
        if verdict.status != VerdictStatus::Fail || matched.iter().all(|names| names.is_empty()) {
            return Ok(verdict);
        }
        for (finding, exceptions) in std::mem::take(&mut verdict.findings)
            .into_iter()
            .zip(matched)
        {
            if exceptions.is_empty() {
                verdict.findings.push(finding);
            } else {
                self.exempted.push(ExemptedFinding {
                    backend_id: verdict.backend_id.clone(),
                    finding,
                    exceptions: exceptions.into_iter().collect(),
                });
            }
        }
        if verdict.findings.is_empty() {
            verdict.status = VerdictStatus::Pass;
        }
        Ok(verdict)
    }

    pub(crate) fn summarize(&self, conclusive_rules: &BTreeSet<String>) -> ExceptionSummary {
        // Keep backend evidence intact. Borrow the identities so overlapping declarations
        // do not copy a fingerprint per match.
        let mut observed: HashMap<(&str, &str), HashSet<&str>> = HashMap::new();
        for exemption in &self.exempted {
            let finding = &exemption.finding;
            for name in &exemption.exceptions {
                observed
                    .entry((&finding.rule, name))
                    .or_default()
                    .insert(&finding.fingerprint);
            }
        }
        let mut summary = ExceptionSummary::default();
        for (rule, declarations) in &self.declared {
            let inactive = self.inactive_rules.contains(rule);
            let conclusive = conclusive_rules.contains(rule);
            let nonempty = self.nonempty_domains.contains(rule);
            let mut undetermined = false;
            for (name, declaration) in declarations {
                let matched_violations = observed
                    .get(&(rule.as_str(), name.as_str()))
                    .map_or(0, HashSet::len);
                summary.usage.push(ExceptionUsage {
                    rule: rule.clone(),
                    name: name.clone(),
                    kind: declaration.kind,
                    source_file: "siv/exceptions.siv".into(),
                    line: declaration.line,
                    matched_violations,
                    inactive,
                    conclusive,
                });
                if inactive || matched_violations > 0 {
                    continue;
                }
                if !conclusive {
                    undetermined = true;
                } else if nonempty || declaration.kind == ExceptionKind::Fingerprint {
                    summary.stale.push(StaleException {
                        rule: rule.clone(),
                        name: name.clone(),
                    });
                }
            }
            if undetermined {
                summary.undetermined_rules.push(rule.clone());
            }
        }
        summary
    }
}

#[derive(Default)]
pub(crate) struct EntityExemptions(HashMap<String, Option<ExceptionNames>>);
