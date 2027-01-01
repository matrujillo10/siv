use crate::baseline::{fingerprint, violation_ids};
use crate::declarative::DeclarativeEvaluation;
use crate::error::Result;
use crate::evidence::{EvidenceBackend, RunEvidence};
use rusqlite::Connection;
use siv_ir::ast::ExceptionsDecl;
use siv_ir::verdict::{BackendVerdict, ExemptedFinding, StaleException, VerdictStatus};
use siv_solver::MergedModel;
use std::collections::{BTreeMap, BTreeSet, HashMap};

type ExceptionNames = BTreeSet<String>;

enum ExceptionKind {
    Scope,
    Fingerprint,
}

/// Tracks raw matches before effective failures pass to the baseline ratchet.
#[derive(Default)]
pub(crate) struct Exceptions {
    declared: BTreeMap<String, BTreeMap<String, ExceptionKind>>,
    nonempty_domains: BTreeSet<String>,
    by_fingerprint: BTreeMap<String, BTreeMap<String, ExceptionNames>>,
    matched: BTreeMap<String, ExceptionNames>,
    pub(crate) exempted: Vec<ExemptedFinding>,
}

impl Exceptions {
    pub(crate) fn new(merged: &MergedModel, exceptions: Option<&ExceptionsDecl>) -> Self {
        let mut tracker = Self::default();
        for exception in &merged.exceptions {
            tracker
                .declared
                .entry(exception.rule_name.clone())
                .or_default()
                .insert(exception.id.clone(), ExceptionKind::Scope);
        }
        if let Some(exceptions) = exceptions {
            for item in &exceptions.items {
                if let (Some(id), Some(fingerprint)) = (&item.name, &item.fingerprint) {
                    let rule = item.rule.as_dotted();
                    tracker
                        .declared
                        .entry(rule.clone())
                        .or_default()
                        .insert(id.clone(), ExceptionKind::Fingerprint);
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
        let applied = self.matched.entry(verdict.rule.clone()).or_default();
        for (finding, exceptions) in std::mem::take(&mut verdict.findings)
            .into_iter()
            .zip(matched)
        {
            if exceptions.is_empty() {
                verdict.findings.push(finding);
            } else {
                applied.extend(exceptions.iter().cloned());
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

    pub(crate) fn undetermined(&self, conclusive_rules: &BTreeSet<String>) -> Vec<String> {
        self.declared
            .iter()
            .filter(|(rule, names)| {
                !conclusive_rules.contains(*rule)
                    && self
                        .matched
                        .get(*rule)
                        .is_none_or(|matched| names.keys().any(|name| !matched.contains(name)))
            })
            .map(|(rule, _)| rule.clone())
            .collect()
    }

    pub(crate) fn stale(&self, conclusive_rules: &BTreeSet<String>) -> Vec<StaleException> {
        self.declared
            .iter()
            .filter(|(rule, _)| conclusive_rules.contains(*rule))
            .flat_map(|(rule, names)| {
                let matched = self.matched.get(rule);
                let nonempty = self.nonempty_domains.contains(rule);
                names
                    .iter()
                    .filter(move |(name, kind)| {
                        (nonempty || matches!(kind, ExceptionKind::Fingerprint))
                            && matched.is_none_or(|matched| !matched.contains(*name))
                    })
                    .map(|(name, _)| StaleException {
                        rule: rule.clone(),
                        name: name.clone(),
                    })
            })
            .collect()
    }
}

#[derive(Default)]
pub(crate) struct EntityExemptions(HashMap<String, Option<ExceptionNames>>);
