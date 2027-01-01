//! Extractor-package certification: fact-schema validation, fixture comparison and the
//! determinism checks (see [`super::incremental`]).

mod paired;

use super::incremental::{ScratchDir, run_determinism_check};
use super::report::{ExtractorFixtureSummary, ExtractorL2Report};
use crate::error::{L2Error, Result};
use siv_ir::fact::FactRecord;
use siv_ir::manifest::ExtractorRuntimeConfig;
use siv_pkg::load_extractor_package;
use siv_store::ExtractorSchema;
use siv_store::{FactStore, parse_jsonl};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

pub(super) fn run_fixture(
    ext_root: &Path,
    manifest: &siv_ir::manifest::ExtractorManifest,
    runtime: &ExtractorRuntimeConfig,
    input: &Path,
    store: &mut FactStore,
    no_cache: bool,
) -> siv_store::Result<siv_store::ExtractorRunStats> {
    let prepared = siv_store::prepare_cli_extractor(ext_root, manifest, runtime, input, no_cache)?;
    siv_store::extractor::execute_fixture_extractor(prepared, store, no_cache)
}

/// Runs L2 certification on an Extractor package (`siv.extractor.toml`, ADR-007 & ADR-012):
/// 1. Validates declared `schema.siv` and checks every emitted entity/attribute/relation against it.
/// 2. Checks every named fixture and suite-wide input and output coverage.
/// 3. Checks identity across clean roots, creation orders and cached runs, with additional
///    single-file edit checks for `cache_scope = "per_file"`.
pub fn certify_extractor_package(pkg_dir: &Path) -> Result<ExtractorL2Report> {
    let ext = load_extractor_package(pkg_dir)?;
    let schema = ExtractorSchema::new(ext.schema.clone());
    let mut schema_violations = Vec::new();
    let mut fixtures = Vec::new();
    let mut largest: Option<(usize, FixtureInput)> = None;

    let mut largest_pair = None;
    let mut selected_files = 0;
    let mut duplicate_ids = false;
    let mut missing_types: BTreeSet<_> = ext
        .schema
        .entity_fields
        .keys()
        .map(String::as_str)
        .collect();
    let mut missing_relations: BTreeSet<_> = ext
        .schema
        .metamodels
        .values()
        .flat_map(|m| &m.relations)
        .map(|r| r.canonical.as_str())
        .collect();

    for fdir in fixture_dirs(pkg_dir)? {
        let size = fdir.file_name().unwrap_or_default().to_string_lossy();
        let expected_path = fdir.join("expected.facts.jsonl");
        if !expected_path.is_file() {
            fixtures.push(ExtractorFixtureSummary {
                size: size.to_string(),
                passed: false,
                expected_entities: 0,
                actual_entities: 0,
                expected_relations: 0,
                actual_relations: 0,
                detail: format!("missing {}", expected_path.display()),
            });
            continue;
        }

        let exp_src = fs::read_to_string(&expected_path).map_err(|source| L2Error::Io {
            path: expected_path.clone(),
            source,
        })?;
        if ext.manifest.extractor.temporal {
            let expected =
                siv_store::extractor::TemporalScope::expected_fixture(exp_src.as_bytes())?;
            let input = FixtureInput {
                dir: fdir.join("input"),
                options: load_fixture_options(&fdir)?,
                _scratch: None,
            };
            let (files, actual) = paired::run(&ext, &schema, &input)?;
            selected_files += files;
            let actual = match actual {
                Ok(actual) => actual,
                Err(error) => {
                    if let siv_store::StoreError::FactSchema(reason) = &error {
                        schema_violations.push(format!("{size}: {reason}"));
                    }
                    fixtures.push(paired::failed(&size, &expected, error));
                    continue;
                }
            };
            let report = paired::compare(&schema, &size, &expected, &actual)?;
            if report.passed {
                for row in actual.current.iter().chain(&actual.previous) {
                    match row {
                        FactRecord::Entity { fact_type, .. } => {
                            missing_types.remove(fact_type.as_str());
                        }
                        FactRecord::Relation { name, .. } => {
                            if let Some(canonical) = schema.canonical_relation(name) {
                                missing_relations.remove(canonical);
                            }
                        }
                        FactRecord::Header { .. } => unreachable!(),
                    }
                }
            }
            if files > largest.as_ref().map_or(0, |(n, _)| *n) {
                largest = Some((files, input));
                largest_pair = Some(actual);
            }
            fixtures.push(report);
            continue;
        }
        let input = FixtureInput::load(&fdir)?;
        let (expected_recs, _) = parse_jsonl(Cursor::new(exp_src))?;

        let mut store = FactStore::open_in_memory()?;
        let rt = ExtractorRuntimeConfig {
            targets: vec![siv_ir::manifest::ExtractorTarget::optional(".")],
            trusted: true,
            options: input.options.clone(),
            ..Default::default()
        };
        let stats = run_fixture(&ext.root, &ext.manifest, &rt, &input.dir, &mut store, true)?;
        selected_files += stats.files;
        // Use the actual selection from preflight. Ties retain the first name.
        if stats.files > largest.as_ref().map_or(0, |(n, _)| *n) {
            largest = Some((stats.files, input));
        }

        let actual_entities = store.load_all_entities()?;
        let actual_relations = store.load_all_relations()?;

        validate_facts_against_schema(
            &schema,
            &size,
            &actual_entities,
            &actual_relations,
            &mut schema_violations,
        );

        let exp_ent_count = expected_recs
            .iter()
            .filter(|r| matches!(r, FactRecord::Entity { .. }))
            .count();
        let exp_rel_count = expected_recs
            .iter()
            .filter(|r| matches!(r, FactRecord::Relation { .. }))
            .count();

        let (matched, detail) = if let Some(id) = stats.fixture_duplicate_id {
            duplicate_ids = true;
            (
                false,
                format!("duplicate entity ID '{id}' in actual fixture facts"),
            )
        } else {
            compare_extractor_output(&schema, &expected_recs, &actual_entities, &actual_relations)
        };
        if matched {
            for e in &actual_entities {
                missing_types.remove(e.fact_type.as_str());
            }
            for r in &actual_relations {
                if let Some(canonical) = schema.canonical_relation(&r.name) {
                    missing_relations.remove(canonical);
                }
            }
        }
        fixtures.push(ExtractorFixtureSummary {
            size: size.to_string(),
            passed: matched,
            expected_entities: exp_ent_count,
            actual_entities: actual_entities.len(),
            expected_relations: exp_rel_count,
            actual_relations: actual_relations.len(),
            detail,
        });
    }

    let mut coverage_gaps = Vec::new();
    if selected_files == 0 {
        coverage_gaps.push(format!(
            "no input files matched file_patterns {:?} across the fixture suite",
            ext.manifest.extractor.file_patterns
        ));
    }
    for name in missing_types {
        coverage_gaps.push(format!(
            "no matching fixture demonstrates entity type '{name}'"
        ));
    }
    for name in missing_relations {
        coverage_gaps.push(format!(
            "no matching fixture demonstrates relation '{name}'"
        ));
    }

    let (incremental_determinism_passed, incremental_determinism_detail) =
        if let Some((count, input)) = largest.filter(|_| !duplicate_ids) {
            let outcome = if let Some(pair) = largest_pair {
                paired::repeat(&ext, &schema, &input, count, &pair)?
            } else {
                run_determinism_check(&ext.root, &ext.manifest, &input, count)?
            };
            (Some(outcome.passed), Some(outcome.detail))
        } else {
            (None, None)
        };

    let certified = !fixtures.is_empty()
        && fixtures.iter().all(|f| f.passed)
        && schema_violations.is_empty()
        && coverage_gaps.is_empty()
        && incremental_determinism_passed.unwrap_or(true);

    Ok(ExtractorL2Report {
        package: ext.manifest.package.name,
        selected_files,
        coverage_gaps,
        schema_checked: true,
        schema_violations,
        fixtures,
        incremental_determinism_passed,
        incremental_determinism_detail,
        certified,
    })
}

/// Fixture names are arbitrary. Keep diagnostics and replay tie-breaking deterministic.
pub(crate) fn fixture_dirs(pkg_dir: &Path) -> Result<Vec<PathBuf>> {
    let root = pkg_dir.join("l2/fixtures");
    let io = |source| L2Error::Io {
        path: root.clone(),
        source,
    };
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io(e)),
    };
    let mut dirs = Vec::new();
    for entry in entries {
        let path = entry.map_err(io)?.path();
        if fs::metadata(&path)
            .map_err(|source| L2Error::Io {
                path: path.clone(),
                source,
            })?
            .is_dir()
        {
            dirs.push(path);
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// Input shared by certification and governance replay.
pub(crate) struct FixtureInput {
    pub(crate) dir: PathBuf,
    pub(crate) options: serde_json::Map<String, serde_json::Value>,
    _scratch: Option<ScratchDir>,
}

impl FixtureInput {
    pub(crate) fn load(dir: &Path) -> Result<Self> {
        let options = load_fixture_options(dir)?;
        let mut input = dir.join("input");
        // In flat fixtures even broad patterns like **/* must not select the
        // oracle or options. Keep the scratch directory alive through replay.
        let mut scratch = None;
        if !input.is_dir() {
            let copy = ScratchDir::flat_input(dir)?;
            input = copy.0.clone();
            scratch = Some(copy);
        }
        Ok(Self {
            dir: input,
            options,
            _scratch: scratch,
        })
    }
}

/// Reads the optional `options.json` of a fixture directory (`l2/fixtures/<size>/options.json`):
/// a JSON object passed to the extractor as the payload's `options`, so options-driven behaviour
/// can be certified. Absent file: no options (`{}`). Anything but a JSON object is an error
/// naming the file (never silently ignored).
fn load_fixture_options(fixture_dir: &Path) -> Result<serde_json::Map<String, serde_json::Value>> {
    let path = fixture_dir.join("options.json");
    if !path.exists() {
        return Ok(serde_json::Map::new());
    }
    let src = fs::read_to_string(&path).map_err(|source| L2Error::Io {
        path: path.clone(),
        source,
    })?;
    let invalid = |detail: String| L2Error::InvalidFixtureOptions {
        path: path.clone(),
        detail,
    };
    match serde_json::from_str::<serde_json::Value>(&src) {
        Ok(serde_json::Value::Object(map)) => Ok(map),
        Ok(other) => Err(invalid(format!(
            "expected a JSON object, found {}",
            json_kind(&other)
        ))),
        Err(e) => Err(invalid(format!("not valid JSON: {e}"))),
    }
}

fn json_kind(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

/// Verifies every emitted entity, attribute type, and relation against the extractor's `schema.siv` (ADR-012).
pub(super) fn validate_facts_against_schema(
    schema: &ExtractorSchema,
    fixture_size: &str,
    entities: &[siv_store::RawEntity],
    relations: &[siv_store::RawRelation],
    violations: &mut Vec<String>,
) {
    let types: BTreeMap<_, _> = entities
        .iter()
        .map(|e| (e.id.as_str(), e.fact_type.as_str()))
        .collect();
    for e in entities {
        schema.check_entity(&e.id, &e.fact_type, &e.attrs, |message| {
            violations.push(format!(
                "[{fixture_size}] {}:{}: {message}",
                e.source_file, e.line
            ));
        });
    }
    for r in relations {
        schema.check_relation(
            &r.name,
            &r.from_id,
            &r.to_ids,
            |id| types.get(id).copied(),
            |message| {
                violations.push(format!(
                    "[{fixture_size}] {}:{}: {message}",
                    r.source_file, r.line
                ));
            },
        );
    }
}

type Edge<'a> = (&'a str, &'a str, &'a [String], &'a str, usize);

/// Fixture identity is scoped to a whole invocation, including every per-file scope.
/// Compare in canonical order and keep repeated edges (including their locations).
pub(crate) fn compare_extractor_output(
    schema: &ExtractorSchema,
    expected: &[FactRecord],
    actual_entities: &[siv_store::RawEntity],
    actual_relations: &[siv_store::RawRelation],
) -> (bool, String) {
    let mut exp_ent = BTreeMap::new();
    let mut exp_rel: Vec<Edge> = Vec::new();
    let mut duplicates = BTreeSet::new();
    for r in expected {
        match r {
            FactRecord::Header { .. } => {}
            FactRecord::Entity {
                id,
                fact_type,
                attrs,
                source_file,
                line,
            } => {
                if exp_ent
                    .insert(id, (fact_type, attrs, source_file, *line))
                    .is_some()
                {
                    duplicates.insert(id);
                }
            }
            FactRecord::Relation {
                name,
                from,
                to,
                source_file,
                line,
            } => {
                exp_rel.push((
                    schema.canonical_relation(name).unwrap_or(name),
                    from,
                    to,
                    source_file,
                    *line,
                ));
            }
        }
    }
    if let Some(id) = duplicates.first() {
        return (
            false,
            format!("duplicate entity ID '{id}' in expected facts"),
        );
    }
    // execute_fixture_extractor checks actual IDs before scope attribution.
    let act_ent: BTreeMap<_, _> = actual_entities.iter().map(|e| (&e.id, e)).collect();
    for id in exp_ent
        .keys()
        .chain(act_ent.keys())
        .copied()
        .collect::<BTreeSet<_>>()
    {
        let Some(&(ty, attrs, file, line)) = exp_ent.get(id) else {
            return (false, format!("unexpected entity '{id}'"));
        };
        let Some(e) = act_ent.get(id) else {
            return (false, format!("missing entity '{id}'"));
        };
        if ty != &e.fact_type {
            return (
                false,
                format!("entity '{id}' type: expected '{ty}', got '{}'", e.fact_type),
            );
        }
        if attrs != &e.attrs {
            for key in attrs.keys().chain(e.attrs.keys()).collect::<BTreeSet<_>>() {
                if attrs.get(key) != e.attrs.get(key) {
                    let display = |v: Option<&serde_json::Value>| {
                        v.map_or_else(|| "<absent>".to_owned(), ToString::to_string)
                    };
                    return (
                        false,
                        format!(
                            "entity '{id}' attribute '{key}': expected {}, got {}",
                            display(attrs.get(key)),
                            display(e.attrs.get(key))
                        ),
                    );
                }
            }
        }
        if (file, line) != (&e.source_file, e.line) {
            return (
                false,
                format!(
                    "entity '{id}' location: expected {file}:{line}, got {}:{}",
                    e.source_file, e.line
                ),
            );
        }
    }
    let mut act_rel: Vec<Edge> = actual_relations
        .iter()
        .map(|r| {
            (
                schema.canonical_relation(&r.name).unwrap_or(&r.name),
                r.from_id.as_str(),
                r.to_ids.as_slice(),
                r.source_file.as_str(),
                r.line,
            )
        })
        .collect();
    exp_rel.sort_unstable();
    act_rel.sort_unstable();
    for i in 0..exp_rel.len().max(act_rel.len()) {
        if exp_rel.get(i) != act_rel.get(i) {
            let display = |edge: Option<&Edge>| match edge {
                Some((name, from, to, file, line)) => {
                    format!("{name} '{from}' -> {to:?} at {file}:{line}")
                }
                None => "<absent>".to_owned(),
            };
            return (
                false,
                format!(
                    "relation mismatch: expected {}, got {}",
                    display(exp_rel.get(i)),
                    display(act_rel.get(i))
                ),
            );
        }
    }
    (true, "exact match".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_ids_and_first_differences_are_order_independent() {
        let file =
            siv_lang::parse_file("schema.siv", "metamodel M { entity A { n: Int } }").unwrap();
        let schema = ExtractorSchema::new(siv_lang::typecheck_files(&[file]).unwrap().into());
        let rows = |id: &str, n: usize, line: usize| FactRecord::Entity {
            id: id.into(),
            fact_type: "M.A".into(),
            attrs: BTreeMap::from([("n".into(), n.into())]),
            source_file: "a.txt".into(),
            line,
        };
        let mut store = FactStore::open_in_memory().unwrap();
        store
            .replace_scope_facts(
                "demo",
                "1",
                "scope",
                "hash",
                &[rows("b", 3, 5), rows("a", 1, 3)],
            )
            .unwrap();
        let actual = store.load_all_entities().unwrap();
        for pair in [(1, 1), (1, 2), (2, 1)] {
            let expected = [rows("a", pair.0, 3), rows("a", pair.1, 3), rows("b", 3, 5)];
            let (matched, detail) = compare_extractor_output(&schema, &expected, &actual, &[]);
            assert!(!matched);
            assert_eq!(detail, "duplicate entity ID 'a' in expected facts");
        }
        let mismatch = |expected: &[FactRecord]| {
            let (matched, detail) = compare_extractor_output(&schema, expected, &actual, &[]);
            assert!(!matched);
            detail
        };
        let mut wrong = [rows("b", 2, 5), rows("a", 4, 3)];
        let detail = mismatch(&wrong);
        assert_eq!(detail, "entity 'a' attribute 'n': expected 4, got 1");
        wrong.reverse();
        assert_eq!(detail, mismatch(&wrong));
        assert_eq!(
            mismatch(&[rows("a", 1, 8), rows("b", 3, 5)]),
            "entity 'a' location: expected a.txt:8, got a.txt:3"
        );
    }

    #[test]
    fn validates_every_destination_of_a_unary_relation() {
        let file = siv_lang::parse_file(
            "schema.siv",
            "metamodel M { entity A {} entity B {} relation A.links(B) }",
        )
        .unwrap();
        let env = ExtractorSchema::new(siv_lang::typecheck_files(&[file]).unwrap().into());
        for (targets, expected) in [
            (r#"["b","c"]"#, None),
            (r#"["b","a"]"#, Some("got 'a' (M.A)")),
            ("[]", Some("no targets")),
        ] {
            let facts = r#"{"kind":"entity","id":"a","type":"M.A"}
{"kind":"entity","id":"b","type":"M.B"}
{"kind":"entity","id":"c","type":"M.B"}
{"kind":"relation","name":"M.A.links","from":"a","to":TARGETS}"#
                .replace("TARGETS", targets);
            let (records, _) = parse_jsonl(Cursor::new(facts)).unwrap();
            let mut store = FactStore::open_in_memory().unwrap();
            store
                .replace_scope_facts("demo", "1", "scope", "hash", &records)
                .unwrap();
            let mut violations = Vec::new();
            validate_facts_against_schema(
                &env,
                "small",
                &store.load_all_entities().unwrap(),
                &store.load_all_relations().unwrap(),
                &mut violations,
            );
            match expected {
                None => assert!(violations.is_empty(), "{violations:?}"),
                Some(msg) => assert!(
                    violations.len() == 1 && violations[0].contains(msg),
                    "{violations:?}"
                ),
            }
        }
    }
}
