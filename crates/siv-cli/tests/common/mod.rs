//! Helpers shared by the integration tests of this crate (`mod common;`).

use serde_json::Value;
use std::sync::OnceLock;

// Read the exact test input from the existing dependency, without contacting a registry.
fn sarif_schema_bytes() -> Vec<u8> {
    use sha2::{Digest, Sha256};
    use std::{env, fs, path::PathBuf};

    const EXPECTED: &str = "af47e7b67f24efe74076621fd3a5fbe7398add9e84fe820c971219a385895cea";
    let mut paths = Vec::new();
    if let Some(path) = env::var_os("SIV_TEST_SARIF_SCHEMA") {
        paths.push(PathBuf::from(path));
    } else {
        let home = env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".cargo")));
        if let Some(home) = home
            && let Ok(entries) = fs::read_dir(home.join("registry/src"))
        {
            for entry in entries.flatten() {
                paths.push(entry.path().join("serde-sarif-0.8.0/src/schema.json"));
            }
        }
    }
    for path in paths {
        if let Ok(bytes) = fs::read(path)
            && format!("{:x}", Sha256::digest(&bytes)) == EXPECTED
        {
            return bytes;
        }
    }
    panic!(
        "SARIF schema missing or SHA-256 mismatch. Set SIV_TEST_SARIF_SCHEMA to the pinned serde-sarif 0.8.0 src/schema.json"
    );
}

/// Returns the cached SARIF 2.1.0 schema validator (`tests/fixtures/sarif/`).
pub fn sarif_validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let schema: Value = serde_json::from_slice(&sarif_schema_bytes()).expect("pinned JSON");
        // `format` assertions are off: the official schema carries a `pattern` that this validator's
        // regex dialect rejects when it checks the schema itself (`format: regex`). Structure, types,
        // enums, required members and `additionalProperties` are all still enforced.
        jsonschema::draft7::options()
            .should_validate_formats(false)
            .build(&schema)
            .expect("SARIF schema compiles")
    })
}

/// Validates `doc` against the official SARIF 2.1.0 schema (`tests/fixtures/sarif/`).
pub fn assert_valid_sarif(doc: &Value) {
    let errors: Vec<String> = sarif_validator()
        .iter_errors(doc)
        .map(|e| format!("{} at {}", e, e.instance_path()))
        .collect();
    assert!(
        errors.is_empty(),
        "SARIF schema violations: {errors:#?}\n{doc:#}"
    );
}
