//! The same installed inventory serves people, agents and the documentation build.
use serde_json::Value;
use std::process::Command;

#[test]
fn installed_reference_is_read_only_and_includes_nested_commands() {
    let cwd = std::env::temp_dir().join(format!("siv_reference_{}", std::process::id()));
    std::fs::create_dir(&cwd).unwrap();
    let invoke = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_siv"))
            .current_dir(&cwd)
            .env("PATH", "")
            .args(["--project", "missing"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let human = invoke(&["reference"]);
    let json = invoke(&["reference", "--format", "json"]);
    assert_eq!(json, invoke(&["--format", "json", "reference"]));
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0);
    std::fs::remove_dir(cwd).unwrap();

    let inventory: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(inventory["schema_version"], 1);
    assert_eq!(inventory["build"]["version"], env!("CARGO_PKG_VERSION"));
    if let Some(revision) = option_env!("SIV_BUILD_REVISION") {
        assert_eq!(inventory["build"]["revision"], revision);
    }
    let commands = inventory["commands"].as_array().unwrap();
    let args = |path: &str| {
        commands.iter().find(|c| c["path"] == path).unwrap()["arguments"]
            .as_array()
            .unwrap()
    };
    for path in [
        "siv",
        "siv reference",
        "siv baseline freeze",
        "siv govern authorize",
        "siv cache clear",
    ] {
        assert!(commands.iter().any(|c| c["path"] == path), "{path}");
    }
    assert!(commands.iter().all(|c| c["path"] != "siv help"));
    for cmd in commands {
        for arg in cmd["arguments"].as_array().unwrap() {
            assert!(arg.get("id").is_none());
            let positional = arg["long"].is_null() && arg["short"].is_null();
            assert_eq!(arg["position"].is_number(), positional, "{arg}");
        }
    }
    for (path, name) in [
        ("siv test", "PACKAGE"),
        ("siv certify", "PACKAGE"),
        ("siv ingest", "SOURCE"),
    ] {
        let arg = args(path).iter().find(|a| a["position"] == 1).unwrap();
        assert!(arg["syntax"].as_str().unwrap().contains(name), "{arg}");
    }
    let mode = args("siv govern authorize")
        .iter()
        .find(|arg| arg["long"] == "--mode")
        .unwrap();
    assert_eq!(mode["defaults"], serde_json::json!(["enforce"]));
    assert_eq!(mode["choices"], serde_json::json!(["enforce", "audit"]));
    assert!(args("siv").iter().any(|a| a["long"] == "--project"));
    assert!(args("siv run").iter().all(|a| a["long"] != "--project"));
    assert!(args("siv run").iter().any(|a| a["long"] == "--staged"));
    assert!(args("siv test").iter().any(|a| a["long"] == "--rule"));
    assert!(args("siv certify").iter().all(|a| a["long"] != "--rule"));
    assert!(human.contains("siv baseline freeze [OPTIONS]"));
    assert!(human.contains("--allow-grow"));
}
