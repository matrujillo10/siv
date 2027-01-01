#![cfg(unix)]

use siv_ir::verdict::{BaselineEntry, ExitCode};
use siv_runner::{
    BaselineFile, EvaluationOptions, EvaluationRun, EvidenceState, RunOptions, compare_evaluations,
    evaluate_project, fingerprint, params_hash, run_project,
};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

struct ProjectPair {
    root: PathBuf,
    base: PathBuf,
    candidate: PathBuf,
}

impl ProjectPair {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("siv-evidence-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let base = root.join("base");
        let candidate = root.join("candidate");
        for project in [&base, &candidate] {
            write(
                project,
                "siv/deps.toml",
                r#"
[rulesets]
sample = { path = "../package" }
[extractors]
sample = { path = "../extractor" }
"#,
            );
            write(
                project,
                "siv/runtime.toml",
                r#"
[extractors.sample]
targets = ["data"]
"#,
            );
            write(
                project,
                "siv/binder.siv",
                "binder sample { bind things: raw.Thing as M.T }",
            );
            write(
                project,
                "package/siv.ruleset.toml",
                r#"
[package]
name = "sample"
version = "0.1.0"
[ruleset]
metamodel = "meta.siv"
rules = ["rule.siv"]
"#,
            );
            write(
                project,
                "package/meta.siv",
                "metamodel M { entity T { name: String } }",
            );
            write(
                project,
                "extractor/siv.extractor.toml",
                r#"
[package]
name = "sample"
version = "0.1.0"
[extractor]
dependencies = []
schema = "schema.siv"
cache_scope = "per_target"
file_patterns = ["**/*.jsonl"]
command = ["python3", "extract.py"]
"#,
            );
            write(
                project,
                "extractor/schema.siv",
                "metamodel raw { entity Thing { name: String } }",
            );
            write(
                project,
                "extractor/extract.py",
                r#"
import json
import sys
from pathlib import Path
payload = json.load(sys.stdin)
assert Path("extractor").is_dir()
for target in payload["targets"]:
    for filename in target["files"]:
        print(Path(filename).read_text(), end="")
"#,
            );
        }
        Self {
            root,
            base,
            candidate,
        }
    }

    fn facts(&self, rows: &[(&str, &str)]) {
        let data: String = rows
            .iter()
            .map(|(id, name)| {
                format!(
                    "{}\n",
                    serde_json::json!({
                        "kind": "entity",
                        "id": id,
                        "type": "raw.Thing",
                        "attrs": {"name": name},
                        "source_file": "data/facts.jsonl",
                        "line": 1,
                    })
                )
            })
            .collect();
        write(&self.candidate, "data/facts.jsonl", &data);
    }

    fn evaluate(&self, verifier: &Path) -> EvaluationRun {
        self.evaluate_with_l1(verifier, false)
    }

    fn evaluate_with_l1(&self, verifier: &Path, l1: bool) -> EvaluationRun {
        let project = siv_pkg::load_project(verifier).unwrap();
        let mut options = EvaluationOptions::new(verifier, &self.candidate);
        options.l1 = l1;
        options.temp_dir = Some(self.root.join("temporary"));
        if verifier.join("tools").is_dir() {
            let inherited = std::env::var_os("PATH").unwrap();
            let path =
                std::iter::once(verifier.join("tools")).chain(std::env::split_paths(&inherited));
            options.path = Some(std::env::join_paths(path).unwrap());
        }
        evaluate_project(&project, &options).unwrap()
    }
}

impl Drop for ProjectPair {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write(root: &Path, file: &str, contents: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn rule(project: &Path, invariant: &str) {
    write(
        project,
        "package/rule.siv",
        &format!(
            "rule sample.check on M {{ allow baseline summary \"Check\" docs \"d\" invariant {{ {invariant} }} }}"
        ),
    );
}

fn formal(project: &Path, rule: &str, script: &str) {
    write(
        project,
        "package/backends/native/backend.toml",
        &format!(
            r#"
id = "native"
rule = "{rule}"
kind = "formal"
regime = "exact_static"
command = ["/bin/sh", "check.sh"]
timeout_ms = 1000
"#
        ),
    );
    write(project, "package/backends/native/check.sh", script);
}

#[test]
fn comparison_uses_the_same_system_and_keeps_complete_ordered_tuple_differences() {
    let pair = ProjectPair::new("coverage");
    let additional: Vec<_> = (0..12).map(|i| format!("entity-{i}")).collect();
    let mut facts = vec![("old", "old"), ("new", "new")];
    facts.extend(additional.iter().map(|id| (id.as_str(), id.as_str())));
    pair.facts(&facts);
    rule(
        &pair.base,
        r#"for a: T, b: T when a.name == "old" and a.name != b.name assert false"#,
    );
    rule(
        &pair.candidate,
        r#"for a: T, b: T when a.name == "new" and a.name != b.name assert false"#,
    );

    let base = pair.evaluate(&pair.base);
    let candidate = pair.evaluate(&pair.candidate);
    assert_eq!(base.report.exit_code, ExitCode::Fail);
    assert_eq!(candidate.report.exit_code, ExitCode::Fail);
    let comparison = compare_evaluations(&base, &candidate).unwrap();
    let backend = &comparison.backends[0];
    assert_eq!(backend.state, EvidenceState::Known, "{backend:?}");
    let coverage = backend.coverage.as_ref().unwrap();
    assert_eq!(coverage, &backend.violations);
    assert_eq!((coverage.before, coverage.after), (13, 13));
    assert_eq!((coverage.lost.count, coverage.gained.count), (13, 13));
    let mut lost: Vec<_> = facts
        .iter()
        .filter(|(id, _)| *id != "old")
        .map(|(id, _)| fingerprint("sample.check", &["old", id]))
        .collect();
    lost.sort();
    assert_eq!(coverage.lost.sample, lost[..10]);
    let bytes: Vec<u8> = lost
        .iter()
        .flat_map(|fp| siv_store::comparison::parse_identity(fp).unwrap())
        .collect();
    assert_eq!(
        coverage.lost.digest,
        format!("sha256:{}", siv_store::sha256_hex(&bytes))
    );

    rule(
        &pair.candidate,
        r#"for a: T when a.name == "new" assert false"#,
    );
    let different_arity = pair.evaluate(&pair.candidate);
    let comparison = compare_evaluations(&base, &different_arity).unwrap();
    let coverage = comparison.backends[0].coverage.as_ref().unwrap();
    assert_eq!((coverage.lost.count, coverage.gained.count), (13, 1));
    assert_eq!(
        coverage.gained.sample,
        [fingerprint("sample.check", &["new"])]
    );
    assert!(!pair.base.join(".siv/cache/facts.db").exists());
    assert!(!pair.candidate.join(".siv/cache/facts.db").exists());
    drop((base, candidate, different_arity));
    assert_eq!(
        fs::read_dir(pair.root.join("temporary")).unwrap().count(),
        0
    );
}

#[test]
fn named_exceptions_keep_raw_matches_visible_and_preserve_baselines() {
    let pair = ProjectPair::new("exceptions");
    pair.facts(&[("legacy", "legacy"), ("good", "good")]);
    let violation = fingerprint("sample.check", &["legacy"]);
    for project in [&pair.base, &pair.candidate] {
        rule(project, r#"for t: T assert t.name == "good""#);
    }
    write(
        &pair.candidate,
        "siv/exceptions.siv",
        &format!(
            r#"
exceptions sample {{
  except scope_a on sample.check for things when name == "legacy" because "A"
  except scope_b on sample.check for things when name == "legacy" because "B"
  except exact on sample.check fingerprint "{violation}" because "Tracked"
  except stale on sample.check for things when name == "good" because "Stale"
}}
"#
        ),
    );
    let baseline = BaselineFile::new(
        "sample.check",
        &params_hash(&BTreeMap::new()),
        vec![BaselineEntry {
            fingerprint: violation.clone(),
            tuple: vec!["legacy".into()],
            source_hint: None,
            extra: BTreeMap::new(),
        }],
    );
    write(
        &pair.candidate,
        "siv/baselines/sample.check.json",
        &baseline.render(),
    );
    let ordinary = run_project(&RunOptions::new(&pair.candidate)).unwrap();
    assert_eq!(ordinary.exit_code, ExitCode::Fail);
    assert_eq!(ordinary.stale_exceptions[0].name, "stale");
    assert_eq!(ordinary.stale_baseline_entries, 0);
    assert_eq!(ordinary.exempted_violations, 1);
    let exemptions = &ordinary.exempted_findings;
    assert_eq!(exemptions.len(), 1);
    assert_eq!(exemptions[0].exceptions, ["exact", "scope_a", "scope_b"]);
    assert_eq!(exemptions[0].finding.fingerprint, violation);
    let base = pair.evaluate(&pair.base);
    let candidate = pair.evaluate_with_l1(&pair.candidate, true);
    assert_eq!(candidate.report, ordinary);
    let comparison = compare_evaluations(&base, &candidate).unwrap();
    let backend = &comparison.backends[0];
    assert_eq!(
        (backend.violations.before, backend.violations.after),
        (1, 1)
    );
    assert_eq!(backend.violations.lost.count, 0);
    assert_eq!(
        backend.exemptions.gained.sample.as_slice(),
        std::slice::from_ref(&violation),
    );
    assert_eq!(
        comparison.baselines["sample.check"].gained.sample,
        [violation]
    );

    pair.facts(&[]);
    let empty_domain = pair.evaluate(&pair.candidate);
    let stale: Vec<_> = empty_domain
        .report
        .stale_exceptions
        .iter()
        .map(|exception| exception.name.as_str())
        .collect();
    assert_eq!(stale, ["exact"]);
    assert_eq!(empty_domain.report.stale_baseline_entries, 1);
}

#[test]
fn backends_have_independent_raw_findings_and_opaque_coverage() {
    let pair = ProjectPair::new("backends");
    pair.facts(&[("legacy", "legacy")]);
    let emits = r#"
set -eu
test -f marker
test -f "$SIV_SYSTEM_ROOT/data/facts.jsonl"
test -d "$TMPDIR"
check-verifier-path
printf '%s\n' '{"entity_id":"legacy","message":"Legacy"}' '{"kind":"done","status":"fail"}'
"#;
    for project in [&pair.base, &pair.candidate] {
        write(project, "marker", "verifier");
        let marker = "tools/check-verifier-path";
        write(
            project,
            marker,
            r#"#!/bin/sh
test "$(pwd -P)" = "$(cd "$(dirname "$0")/.." && pwd -P)"
"#,
        );
        fs::set_permissions(project.join(marker), fs::Permissions::from_mode(0o755)).unwrap();
        formal(project, "sample.check", emits);
        write(
            project,
            "package/rule.siv",
            r#"opaque rule sample.check on M {summary "check" docs "d" reason "external"}"#,
        );
        let native =
            fs::read_to_string(project.join("package/backends/native/backend.toml")).unwrap();
        write(
            project,
            "package/backends/alternate/backend.toml",
            &format!(
                "{}cacheable = true\n",
                native.replace("native", "alternate")
            ),
        );
        write(project, "package/backends/alternate/check.sh", emits);
    }
    write(
        &pair.candidate,
        "package/backends/alternate/check.sh",
        r#"cat >/dev/null
echo '{"kind":"done","status":"pass"}'
"#,
    );
    let base = pair.evaluate(&pair.base);
    let candidate = pair.evaluate(&pair.candidate);
    // Opt-in on the alternate backend never enables replay for a separate
    // verifier/system pair with its own cwd, scratch directory and toolchain.
    let repeated = pair.evaluate(&pair.candidate);
    assert!(!repeated.report.projection_skipped);
    let backends = &repeated.report.verdicts[0].backends;
    assert_eq!(backends.len(), 2);
    assert!(backends.iter().all(|backend| !backend.cache_hit));
    assert_eq!(candidate.report.exit_code, ExitCode::Fail);
    let comparison = compare_evaluations(&base, &candidate).unwrap();
    assert_eq!(comparison.backends.len(), 2);
    assert_eq!(comparison.backends[0].violations.lost.count, 1);
    let native = &comparison.backends[1];
    assert_eq!(native.backend, "native");
    assert_eq!(native.state, EvidenceState::Opaque);
    assert!(native.coverage.is_none());
    assert_eq!((native.violations.before, native.violations.after), (1, 1));

    write(
        &pair.candidate,
        "siv/exceptions.siv",
        &format!(
            "exceptions sample {{ except exact on sample.check fingerprint \"{}\" because \"Tracked\" }}",
            fingerprint("sample.check", &["legacy"])
        ),
    );
    // Both independent backends observed the same violation.
    write(
        &pair.candidate,
        "package/backends/alternate/check.sh",
        emits,
    );
    let both = pair.evaluate(&pair.candidate);
    assert_eq!(both.report.exempted_findings.len(), 2);
    assert_eq!(both.report.exempted_violations, 1);
    assert_eq!(both.report.exception_usage[0].matched_violations, 1);
    fs::remove_dir_all(pair.candidate.join("package/backends/alternate")).unwrap();
    let opaque = pair.evaluate(&pair.candidate);
    assert_eq!(opaque.report.exit_code, ExitCode::Pass);
    let comparison = compare_evaluations(&base, &opaque).unwrap();
    assert_eq!(comparison.backends[1].exemptions.gained.count, 1);
    assert_eq!(comparison.backends[1].violations.lost.count, 0);

    formal(&pair.candidate, "sample.check", "exit 1");
    let failing = pair.evaluate(&pair.candidate);
    assert_eq!(failing.report.exit_code, ExitCode::Error);
    assert!(failing.report.stale_exceptions.is_empty());
    let comparison = compare_evaluations(&base, &failing).unwrap();
    assert_eq!(comparison.backends[1].state, EvidenceState::Inconclusive);
}

#[test]
fn graph_guards_use_their_own_projection_for_coverage_comparisons() {
    let pair = ProjectPair::new("graph");
    let nodes = [("a", "a"), ("b", "b"), ("c", "c")];
    pair.facts(&nodes);
    let location = "data/facts.jsonl";
    let mut data = fs::read_to_string(pair.candidate.join(location)).unwrap();
    for (from, to) in [("a", "b"), ("b", "c")] {
        data.push_str(&format!(
            "{}\n",
            serde_json::json!({
                "kind": "relation", "name": "raw.Thing.edge", "from": from,
                "to": to, "source_file": location, "line": 1,
            })
        ));
    }
    write(&pair.candidate, location, &data);
    for project in [&pair.base, &pair.candidate] {
        write(
            project,
            "extractor/schema.siv",
            "metamodel raw { entity Thing { name: String } relation Thing.edge(Thing) }",
        );
        write(
            project,
            "package/meta.siv",
            "metamodel M { entity T { name: String } relation T.edge(T) }",
        );
        write(
            project,
            "siv/binder.siv",
            r#"
binder sample {
  bind things: raw.Thing as M.T
  bind relation raw.Thing.edge as M.T.edge
}
"#,
        );
    }
    rule(
        &pair.base,
        "for a: T, b: T when a.reaches(b, via: edge) assert false",
    );
    rule(
        &pair.candidate,
        "for a: T, b: T when a.edge(b) assert false",
    );

    let base = pair.evaluate(&pair.base);
    let candidate = pair.evaluate(&pair.candidate);
    let comparison = compare_evaluations(&base, &candidate).unwrap();
    let backend = &comparison.backends[0];
    let coverage = backend
        .coverage
        .as_ref()
        .unwrap_or_else(|| panic!("{backend:?}"));
    assert_eq!((coverage.before, coverage.after), (3, 2));
    assert_eq!(
        coverage.lost.sample,
        [fingerprint("sample.check", &["a", "c"])]
    );
    assert_eq!(coverage.gained.count, 0);

    data.push_str(&format!(
        "{}\n",
        serde_json::json!({
            "kind": "relation", "name": "raw.Thing.edge", "from": "a",
            "to": "missing", "source_file": location, "line": 1,
        })
    ));
    write(&pair.candidate, location, &data);
    for verifier in [&pair.base, &pair.candidate] {
        let project = siv_pkg::load_project(verifier).unwrap();
        let err = evaluate_project(&project, &EvaluationOptions::new(verifier, &pair.candidate))
            .err()
            .expect("neither side may evaluate an invalid graph");
        assert_eq!(err.phase, "binding");
        assert!(err.message.contains("to 'missing'"), "{err}");
    }
}

#[test]
fn global_declarative_rules_compare_empty_tuple_findings_with_opaque_coverage() {
    let pair = ProjectPair::new("global");
    pair.facts(&[("good", "good")]);
    rule(&pair.base, "assert false");
    rule(
        &pair.candidate,
        r#"assert exists t: T where t.name == "good""#,
    );

    let base = pair.evaluate(&pair.base);
    let candidate = pair.evaluate(&pair.candidate);
    assert_eq!(candidate.report.verdicts[0].entities_evaluated, Some(1));
    let comparison = compare_evaluations(&base, &candidate).unwrap();
    let backend = &comparison.backends[0];
    assert_eq!(backend.backend, "declarative");
    assert_eq!(backend.state, EvidenceState::Opaque);
    assert!(backend.coverage.is_none());
    assert_eq!(
        (backend.violations.before, backend.violations.after),
        (1, 0)
    );
    assert_eq!(
        backend.violations.lost.sample,
        [fingerprint::<&str>("sample.check", &[])],
    );
}

#[test]
fn automatic_extractors_reject_undeclared_fact_names_even_with_a_legacy_cache() {
    let pair = ProjectPair::new("schemas");
    rule(&pair.candidate, r#"for t: T assert t.name == "good""#);
    pair.facts(&[("valid", "good")]);
    let project = siv_pkg::load_project(&pair.candidate).unwrap();
    let extractor = &project.extractors["sample"];
    let runtime = &project.runtime.extractors["sample"];
    let db = siv_store::FactStore::default_db_path(&pair.candidate);

    // The lower-level entry point models cache entries that predate output validation.
    // A verified run must refresh them even when the program and inputs did not change.
    let good_facts = fs::read_to_string(pair.candidate.join("data/facts.jsonl")).unwrap();
    for (kind, name, invalid) in [
        (
            "entity type",
            "raw.Other",
            serde_json::json!({
                "kind":"entity","id":"invalid","type":"raw.Other","source_file":"data/facts.jsonl"
            }),
        ),
        (
            "relation",
            "raw.Thing.undeclared",
            serde_json::json!({
                "kind":"relation","name":"raw.Thing.undeclared","from":"valid","to":["valid"],
                "source_file":"data/facts.jsonl"
            }),
        ),
    ] {
        write(
            &pair.candidate,
            "data/facts.jsonl",
            &format!("{good_facts}{invalid}\n"),
        );
        {
            let mut store = siv_store::FactStore::open(&db).unwrap();
            let extract = |store: &mut siv_store::FactStore| {
                siv_store::run_cli_extractor(
                    &extractor.root,
                    &extractor.manifest,
                    runtime,
                    &pair.candidate,
                    store,
                    false,
                )
                .unwrap()
            };
            assert_eq!(extract(&mut store).scopes_extracted, 1);
            assert_eq!(extract(&mut store).cache_hits, 1);
        }

        let message = format!("emitted {kind} '{name}' outside its declared output schema");
        let ordinary = run_project(&RunOptions::new(&pair.candidate)).unwrap_err();
        assert!(ordinary.message.contains(&message), "{ordinary}");

        let mut comparable = EvaluationOptions::new(&pair.candidate, &pair.candidate);
        comparable.temp_dir = Some(pair.root.join("temporary"));
        let Err(error) = evaluate_project(&project, &comparable) else {
            panic!("comparable run accepted {kind} '{name}'");
        };
        assert!(error.message.contains(&message), "{error}");
    }
    pair.facts(&[("valid", "good")]);
    for _ in 0..2 {
        let report = run_project(&RunOptions::new(&pair.candidate)).unwrap();
        assert_eq!(report.exit_code, ExitCode::Pass);
    }
}

#[test]
fn decisive_overflowing_guards_stay_comparable_in_governance() {
    let pair = ProjectPair::new("decisive_guard");
    for project in [&pair.base, &pair.candidate] {
        write(
            project,
            "extractor/schema.siv",
            "metamodel raw { entity Thing { n: Int } }",
        );
        write(
            project,
            "package/meta.siv",
            "metamodel M { entity T { n: Int } }",
        );
    }
    write(
        &pair.candidate,
        "data/facts.jsonl",
        &format!(
            "{}\n",
            serde_json::json!({
                "kind":"entity","id":"a","type":"raw.Thing","attrs":{"n":i64::MAX},
                "source_file":"data/facts.jsonl","line":1
            })
        ),
    );
    rule(
        &pair.base,
        "for a: T when a.n + 1 > 0 or a.n > 0 assert a.n > 0",
    );
    rule(&pair.candidate, "for a: T when a.n < 0 assert a.n > 0");
    let base = pair.evaluate(&pair.base);
    let candidate = pair.evaluate(&pair.candidate);
    for (before, after, counts) in [
        (&base, &base, (1, 1)),
        (&base, &candidate, (1, 0)),
        (&candidate, &base, (0, 1)),
    ] {
        let report = compare_evaluations(before, after).unwrap();
        let backend = &report.backends[0];
        assert_eq!(backend.state, EvidenceState::Known, "{backend:?}");
        let coverage = backend.coverage.as_ref().unwrap();
        assert_eq!((coverage.before, coverage.after), counts);
        assert_eq!(coverage.lost.count, usize::from(counts == (1, 0)));
        assert_eq!(coverage.gained.count, usize::from(counts == (0, 1)));
    }
}

#[test]
fn governance_solver_uses_the_verifier_root_or_its_search_path() {
    use siv_ir::verdict::L1State;
    let pair = ProjectPair::new("solver-resolution");
    pair.facts(&[("a", "valid")]);
    rule(&pair.base, r#"for a: T assert a.name != "invalid""#);
    let wrapper = |root: &Path, name: &str, text: &str| {
        write(root, name, text);
        fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    };
    let check = |binary: &str| {
        write(
            &pair.base,
            "siv/runtime.toml",
            &format!("[solver]\nbinary='{binary}'\n[extractors.sample]\ntargets=['data']\n"),
        );
        let run = pair.evaluate_with_l1(&pair.base, true);
        assert_eq!(run.report.l1.status, L1State::Pass, "{:?}", run.report.l1);
    };
    let valid = "#!/bin/sh\nexec z3 \"$@\"\n";
    let invalid = "#!/bin/sh\nexit 9\n";
    wrapper(&pair.candidate, "solver", invalid);
    wrapper(&pair.base, "solver", valid);
    check("./solver");
    // A same-name file in the verifier must not shadow the configured PATH.
    wrapper(&pair.base, "solver", invalid);
    wrapper(&pair.base, "tools/solver", valid);
    check("solver");
}
