//! Paired fixtures use the runtime row format. A match includes the explicit
//! correspondence map, even when every previous and current fact is identical.
use super::super::incremental::{IncrementalOutcome, copy_dir_all};
use super::{
    ExtractorFixtureSummary, ExtractorSchema, FactRecord, FactStore, FixtureInput, Result,
    ScratchDir, compare_extractor_output,
};
use siv_pkg::LoadedExtractor;
use siv_store::extractor::TemporalScope;
use std::{ffi::OsStr, path::Path};

pub(crate) fn load(dir: &Path, oracle: &str) -> Result<(FixtureInput, TemporalScope)> {
    let expected = TemporalScope::expected_fixture(oracle.as_bytes())?;
    let input = FixtureInput {
        dir: dir.join("input"),
        options: super::load_fixture_options(dir)?,
        _scratch: None,
    };
    Ok((input, expected))
}

pub(crate) fn run(
    ext: &LoadedExtractor,
    schema: &ExtractorSchema,
    input: &FixtureInput,
    verifier: Option<(&Path, Option<&OsStr>)>,
) -> Result<(usize, siv_store::Result<TemporalScope>)> {
    Ok(TemporalScope::run_fixture(
        &input.dir,
        &ext.root,
        &ext.manifest,
        &input.options,
        schema,
        verifier,
    )?)
}

pub(super) fn failed(
    size: &str,
    expected: &TemporalScope,
    error: siv_store::StoreError,
) -> ExtractorFixtureSummary {
    let wanted = expected.previous.iter().chain(&expected.current);
    ExtractorFixtureSummary {
        size: size.to_owned(),
        passed: false,
        expected_entities: wanted
            .clone()
            .filter(|r| matches!(r, FactRecord::Entity { .. }))
            .count(),
        expected_relations: wanted
            .filter(|r| matches!(r, FactRecord::Relation { .. }))
            .count(),
        actual_entities: 0,
        actual_relations: 0,
        detail: format!("{size}: {error}"),
    }
}

pub(crate) fn compare(
    schema: &ExtractorSchema,
    size: &str,
    expected: &TemporalScope,
    actual: &TemporalScope,
) -> Result<ExtractorFixtureSummary> {
    let mut report = ExtractorFixtureSummary {
        size: size.to_owned(),
        passed: true,
        expected_entities: 0,
        actual_entities: 0,
        expected_relations: 0,
        actual_relations: 0,
        detail: "both snapshots and entity pairs matched".to_owned(),
    };
    for (side, wanted, received) in [
        ("previous", &expected.previous, &actual.previous),
        ("current", &expected.current, &actual.current),
    ] {
        let mut store = FactStore::open_in_memory()?;
        store.replace_scope_facts("fixture", "1", ".", "", received)?;
        let entities = store.load_all_entities()?;
        let relations = store.load_all_relations()?;
        report.expected_entities += wanted
            .iter()
            .filter(|r| matches!(r, FactRecord::Entity { .. }))
            .count();
        report.expected_relations += wanted
            .iter()
            .filter(|r| matches!(r, FactRecord::Relation { .. }))
            .count();
        report.actual_entities += entities.len();
        report.actual_relations += relations.len();
        let (matched, detail) = compare_extractor_output(schema, wanted, &entities, &relations);
        if report.passed && !matched {
            report.passed = false;
            report.detail = format!("{side}: {detail}");
        }
    }
    if report.passed
        && let Some(id) = expected
            .pairs
            .keys()
            .chain(actual.pairs.keys())
            .find(|id| expected.pairs.get(*id) != actual.pairs.get(*id))
    {
        report.passed = false;
        report.detail = format!(
            "current entity '{id}' pair: expected {:?}, got {:?}",
            expected.pairs.get(id),
            actual.pairs.get(id)
        );
    }
    Ok(report)
}

pub(super) fn repeat(
    ext: &LoadedExtractor,
    schema: &ExtractorSchema,
    input: &FixtureInput,
    count: usize,
    first: &TemporalScope,
) -> Result<IncrementalOutcome> {
    for reverse in [false, true] {
        let scratch = ScratchDir::new()?;
        copy_dir_all(&input.dir, &scratch.0, reverse)?;
        let replay = FixtureInput {
            dir: scratch.0.clone(),
            options: input.options.clone(),
            _scratch: Some(scratch),
        };
        let (files, actual) = run(ext, schema, &replay, None)?;
        let actual = match actual {
            Ok(actual) => actual,
            Err(error) => {
                return Ok(IncrementalOutcome {
                    passed: false,
                    detail: format!("temporal replay: {error}"),
                });
            }
        };
        if files != count {
            return Ok(IncrementalOutcome {
                passed: false,
                detail: format!(
                    "temporal input selection changed across roots: expected {count}, got {files}"
                ),
            });
        }
        let result = compare(schema, "replay", first, &actual)?;
        if !result.passed {
            return Ok(IncrementalOutcome {
                passed: false,
                detail: format!("temporal replay: {}", result.detail),
            });
        }
    }
    Ok(IncrementalOutcome {
        passed: true,
        detail: format!(
            "paired facts and correspondence stable across clean roots and reversed order ({count} files, uncached)"
        ),
    })
}
