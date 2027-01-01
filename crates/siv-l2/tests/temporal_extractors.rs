//! Package certification must exercise both snapshots without a Git repository.
use siv_l2::certify_extractor_package;
use std::{fs, path::PathBuf};

const EXPECTED: &str = r#"{"snapshot":"previous","fact":{"kind":"entity","type":"Code.Function","id":"f","source_file":"app.fn","line":1}}
{"snapshot":"current","fact":{"kind":"entity","type":"Code.Function","id":"g","source_file":"app.fn","line":1},"pair":{"previous_id":"f","modified":true}}
{"snapshot":"current","fact":{"kind":"relation","name":"Code.Function.calls","from":"g","to":"g","source_file":"app.fn","line":2}}"#;
const SCRIPT: &str = r#"import json, pathlib, sys
request = json.load(sys.stdin)
assert request["options"] == {"calls":True}
assert request["cache_scope"] == "per_target"
target, = request["targets"]
old = None
for tag, side in [("previous", target["previous"]),("current",target)]:
 for file in side["files"]:
    name = pathlib.Path(file).read_text()
    result = {"snapshot":tag, "fact":{"kind":"entity","type":"Code.Function","id":name,"source_file":file,"line":1}}
    if tag=="previous": old=name
    elif old: result["pair"] = {"previous_id":old,"modified":True}
    print(json.dumps(result))
    if tag=="current":
        print(json.dumps({"snapshot":tag,"fact":{"kind":"relation","name":"Function.calls","from":name,"to":name,"source_file":file,"line":2}}))
"#;

struct Package(PathBuf);
impl Drop for Package {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Package {
    fn new(test: &str) -> Self {
        let pkg =
            Self(std::env::temp_dir().join(format!("siv-paired-{test}-{}", std::process::id())));
        fs::create_dir(&pkg.0).unwrap();
        pkg.write("siv.extractor.toml","[package]\nname='functions'\nversion='1.0.0'\n[extractor]\ndependencies=[]\ncommand=['python3','-I','-B','script.py']\ncache_scope='per_target'\nfile_patterns=['*.fn']\ntemporal=true\n");
        pkg.write("script.py", SCRIPT);
        pkg.write(
            "schema.siv",
            "metamodel Code { entity Function {} relation Function.calls(Function) }",
        );
        pkg.sample("options.json", r#"{"calls":true}"#);
        pkg.sample("input/previous/app.fn", "f");
        pkg.sample("input/current/app.fn", "g");
        pkg.sample("expected.facts.jsonl", EXPECTED);
        pkg
    }
    fn write(&self, name: &str, body: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap()
    }
    fn sample(&self, name: &str, body: &str) {
        self.write(&format!("l2/fixtures/change/{name}"), body);
    }
}

#[test]
fn fixtures_check_locations_pairs_and_relations_including_reversed_clean_replay() {
    let p = Package::new("positive");
    for side in ["previous", "current"] {
        p.write(&format!("l2/fixtures/none/input/{side}/.keep"), "");
    }
    p.write("l2/fixtures/none/expected.facts.jsonl", "");
    let result = certify_extractor_package(&p.0).unwrap();
    assert!(result.certified, "{result:?}");
    assert_eq!(result.incremental_determinism_passed, Some(true));
    assert_eq!(result.selected_files, 2);
    assert_eq!(result.fixtures.len(), 2);
    assert_eq!(result.fixtures[0].actual_entities, 2);
    assert_eq!(result.fixtures[0].actual_relations, 1);
    for (wrong, detail) in [
        (EXPECTED.replace("true", "false"), "pair"),
        (EXPECTED.replacen("\"line\":1", "\"line\":3", 1), "previous"),
        (EXPECTED.replace("\"line\":2", "\"line\":4"), "current"),
    ] {
        p.sample("expected.facts.jsonl", &wrong);
        let result = certify_extractor_package(&p.0).unwrap();
        assert!(!result.certified);
        assert!(result.fixtures[0].detail.contains(detail), "{result:?}");
        assert_eq!(result.coverage_gaps.len(), 2);
    }
}

#[test]
fn additions_and_deletions_have_explicit_empty_directories() {
    let p = Package::new("removed");
    fs::remove_file(p.0.join("l2/fixtures/change/input/current/app.fn")).unwrap();
    p.sample("input/current/.keep", "");
    p.sample("expected.facts.jsonl", EXPECTED.lines().next().unwrap());
    p.write("l2/fixtures/new/options.json", r#"{"calls":true}"#);
    p.write("l2/fixtures/new/input/previous/.keep", "");
    p.write("l2/fixtures/new/input/current/app.fn", "g");
    p.write(
        "l2/fixtures/new/expected.facts.jsonl",
        &EXPECTED
            .lines()
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
            .replace(r#","pair":{"previous_id":"f","modified":true}"#, ""),
    );
    let result = certify_extractor_package(&p.0).unwrap();
    assert!(result.certified, "{result:?}");
    fs::rename(
        p.0.join("l2/fixtures/change/input/current"),
        p.0.join("l2/fixtures/change/input/typo"),
    )
    .unwrap();
    assert!(
        certify_extractor_package(&p.0)
            .unwrap_err()
            .to_string()
            .contains("current")
    );
}

#[test]
fn actual_and_expected_rows_have_the_same_closed_grammar() {
    let p = Package::new("malformed");
    p.sample(
        "expected.facts.jsonl",
        &EXPECTED.replace("\"modified\"", "\"changed\""),
    );
    assert!(
        certify_extractor_package(&p.0)
            .unwrap_err()
            .to_string()
            .contains("changed")
    );
    p.sample("expected.facts.jsonl", EXPECTED);
    p.write("script.py", &SCRIPT.replace("\"modified\"", "\"changed\""));
    let report = certify_extractor_package(&p.0).unwrap();
    assert!(!report.certified);
    assert_eq!(report.selected_files, 2);
    assert_eq!(report.fixtures[0].expected_entities, 2);
    assert_eq!(report.fixtures[0].expected_relations, 1);
    assert!(!report.fixtures[0].passed);
    assert!(report.fixtures[0].detail.contains("change:"));
    assert!(report.fixtures[0].detail.contains("changed"));
}

#[test]
fn bad_pair_fails_one_fixture_and_later_fixtures_still_run() {
    let p = Package::new("broken-pair");
    p.write("l2/fixtures/valid/input/previous/app.fn", "f");
    p.write("l2/fixtures/valid/input/current/app.fn", "g");
    p.write("l2/fixtures/valid/options.json", r#"{"calls":true}"#);
    p.write("l2/fixtures/valid/expected.facts.jsonl", EXPECTED);
    p.sample("input/previous/app.fn", "different");
    p.write(
        "script.py",
        &SCRIPT.replace(r#""previous_id":old"#, r#""previous_id":"f""#),
    );
    let report = certify_extractor_package(&p.0).unwrap();
    assert!(!report.certified);
    assert_eq!(report.selected_files, 4);
    assert!(!report.fixtures[0].passed);
    assert!(report.fixtures[0].detail.contains("previous"), "{report:?}");
    assert!(report.fixtures[1].passed);
    assert!(report.coverage_gaps.is_empty());
    assert_eq!(report.incremental_determinism_passed, Some(true));
}

#[test]
fn invalid_output_on_replay_only_is_a_failed_determinism_check() {
    let p = Package::new("malformed-replay");
    p.write(
        "script.py",
        &format!("{SCRIPT}if 'fixtures' not in pathlib.Path(file).parts: print('bad-row')\n"),
    );
    let report = certify_extractor_package(&p.0).unwrap();
    assert!(report.fixtures[0].passed);
    assert!(!report.certified);
    assert_eq!(report.incremental_determinism_passed, Some(false));
    assert!(
        report
            .incremental_determinism_detail
            .unwrap()
            .contains("temporal replay")
    );
}

#[test]
fn pair_metadata_must_survive_clean_root_replay() {
    let p = Package::new("unstable");
    p.write(
        "script.py",
        &SCRIPT.replace(
            "\"modified\":True",
            "\"modified\":'fixtures' in pathlib.Path(file).parts",
        ),
    );
    let report = certify_extractor_package(&p.0).unwrap();
    assert!(report.fixtures[0].passed);
    assert!(!report.certified);
    assert_eq!(report.incremental_determinism_passed, Some(false));
    assert!(
        report
            .incremental_determinism_detail
            .unwrap()
            .contains("pair")
    );
}
