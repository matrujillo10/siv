//! Package certification must exercise both snapshots without a Git repository.
use siv_l2::{certify_extractor_package, compare_extractor_replays, replay_extractor_fixtures};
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

#[test]
fn governance_replays_original_paired_fixtures() {
    let original = Package::new("before-governance");
    let before = replay_extractor_fixtures(&original.0, &original.0, None).unwrap();
    assert!(before.expected_matches["change"]);
    let candidate = Package::new("after-governance");
    candidate.sample("input/previous/app.fn", "wrong");
    candidate.sample("input/current/app.fn", "wrong");
    candidate.sample("options.json", "{}");
    candidate.sample("expected.facts.jsonl", "broken");
    let replay = || replay_extractor_fixtures(&original.0, &candidate.0, None).unwrap();
    assert_eq!(before, replay());
    // Verification must use the supplied PATH even when Python is available on the host.
    let empty_path = candidate.0.join("empty-path");
    fs::create_dir(&empty_path).unwrap();
    let error = replay_extractor_fixtures(&original.0, &candidate.0, Some(empty_path.as_os_str()))
        .unwrap_err();
    assert!(error.to_string().contains("python3"), "{error}");

    // The original oracle includes source hints. Cross-version evidence ignores them.
    candidate.write("script.py", &SCRIPT.replace("\"line\":1", "\"line\":9"));
    let moved = replay();
    assert!(!moved.expected_matches["change"]);
    assert!(compare_extractor_replays(&before, &moved).fixtures["change"].is_empty());

    candidate.write(
        "script.py",
        &SCRIPT.replace("\"modified\":True", "\"modified\":False"),
    );
    let new = replay();
    assert!(!new.expected_matches["change"]);
    let changes = &compare_extractor_replays(&before, &new).fixtures["change"];
    assert_eq!(changes.len(), 1);
    let diff = serde_json::to_value(&changes[0]).unwrap();
    assert_eq!(diff["kind"], "modified");
    assert_eq!(diff["before"]["snapshot"], "current");
    assert_eq!(diff["before"]["pair"]["modified"], true);
    assert_eq!(diff["after"]["pair"]["modified"], false);

    candidate.write(
        "script.py",
        &SCRIPT.replace("if tag==\"current\":", "if tag==\"previous\":"),
    );
    let changes = &compare_extractor_replays(&before, &replay()).fixtures["change"];
    assert_eq!(changes.len(), 2);
    let changes = serde_json::to_value(changes).unwrap();
    assert!(
        changes
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["before"]["snapshot"] == "current" && c["kind"] == "removed")
    );
    assert!(
        changes
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["after"]["snapshot"] == "previous" && c["kind"] == "added")
    );

    candidate.write(
        "script.py",
        &SCRIPT.replace("\"previous_id\":old", "\"previous_id\":\"missing\""),
    );
    let invalid = replay_extractor_fixtures(&original.0, &candidate.0, None).unwrap_err();
    assert!(invalid.to_string().contains("missing"), "{invalid}");
}

#[test]
fn governance_keeps_both_snapshots_of_a_reused_id_and_pair_retargeting() {
    let original = Package::new("reused-original");
    original.sample("input/current/app.fn", "f");
    original.sample("input/previous/other.fn", "h");
    let candidate = Package::new("reused-candidate");
    let replay = |target: &Package, pair| {
        target.write(
            "script.py",
            &SCRIPT.replace(
                "\"previous_id\":old",
                &format!("\"previous_id\":\"{pair}\""),
            ),
        );
        replay_extractor_fixtures(&original.0, &target.0, None).unwrap()
    };
    let before = replay(&original, "f");
    let after = replay(&candidate, "h");
    let diff = &compare_extractor_replays(&before, &after).fixtures["change"];
    assert_eq!(diff.len(), 1);
    let diff = serde_json::to_value(&diff[0]).unwrap();
    assert_eq!(diff["kind"], "modified");
    assert_eq!(diff["before"]["pair"]["previous_id"], "f");
    assert_eq!(diff["after"]["pair"]["previous_id"], "h");

    let mut gone = after.clone();
    gone.fixtures.clear();
    let changes = &compare_extractor_replays(&after, &gone).fixtures["change"];
    assert_eq!(changes.len(), 4);
    assert!(changes.iter().all(|r| r.kind == "removed"));
}

#[test]
fn governance_rejects_a_change_to_the_protected_input_mode() {
    let protected = Package::new("paired-protected");
    let other = Package::new("ordinary-proposed");
    let manifest = "siv.extractor.toml";
    let original = fs::read_to_string(other.0.join(manifest)).unwrap();
    other.write(
        manifest,
        &original.replace("temporal=true", "temporal=false"),
    );
    for (a, b) in [(&protected, &other), (&other, &protected)] {
        let err = replay_extractor_fixtures(&a.0, &b.0, None).unwrap_err();
        assert!(err.to_string().contains("temporal input mode"), "{err}");
    }
}
