//! Formal back-ends run through the unified subprocess runner (ADR-005 amendment 4): every
//! abnormal ending is an `ERROR` verdict with a clear message, never `PASS`, a hang or a panic.
#![cfg(unix)]

use siv_ir::backend::BackendInput;
use siv_ir::manifest::BackendManifest;
use siv_ir::verdict::{BackendVerdict, ErrorKind, L2Tier, VerdictStatus};
use siv_runner::run_formal_backend;
use std::path::Path;
use std::time::{Duration, Instant};

const DONE_PASS: &str = r#"{"kind":"done","status":"pass"}"#;

fn input_with_entities(n: usize) -> BackendInput {
    let entities: Vec<_> = (0..n)
        .map(|i| {
            serde_json::json!({
                "id": format!("e:{i}"),
                "types": ["t.Thing"],
                "attrs": {"padding": "p".repeat(100)},
                "source_file": "a.py",
                "line": i,
            })
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "rule": "t.rule", "entities": entities, "relations": []
    }))
    .expect("valid BackendInput")
}

fn manifest(script: &str, timeout_ms: u64) -> BackendManifest {
    serde_json::from_value(serde_json::json!({
        "id": "formal-sub",
        "rule": "t.rule",
        "regime": "exact_static",
        "kind": "formal",
        "command": ["sh", "-c", script],
        "timeout_ms": timeout_ms,
    }))
    .expect("valid backend manifest")
}

fn run(script: &str, timeout_ms: u64, input: &BackendInput) -> (BackendVerdict, Duration) {
    let started = Instant::now();
    let v = run_formal_backend(
        Path::new("."),
        &manifest(script, timeout_ms),
        input,
        L2Tier::Differential,
    );
    (v, started.elapsed())
}

#[test]
fn hanging_backend_with_grandchildren_is_a_timeout_error_and_does_not_hang_the_host() {
    let (v, elapsed) = run("sleep 60 & sleep 60", 400, &input_with_entities(0));
    assert_eq!(v.status, VerdictStatus::Error, "{v:#?}");
    let err = v.error.as_ref().unwrap();
    assert_eq!(err.kind, ErrorKind::Timeout);
    assert!(
        err.stderr_excerpt.contains("timed out after 400ms"),
        "{}",
        err.stderr_excerpt
    );
    assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
}

#[test]
fn backend_that_spams_stdout_is_killed_and_reported_as_bounded_error() {
    let (v, elapsed) = run(
        "yes '{\"kind\":\"noise\"}'",
        60_000,
        &input_with_entities(0),
    );
    assert_eq!(v.status, VerdictStatus::Error, "{v:#?}");
    let err = v.error.as_ref().unwrap();
    assert_eq!(err.kind, ErrorKind::InvalidOutput);
    assert!(
        err.stderr_excerpt.contains("output limit exceeded"),
        "{}",
        err.stderr_excerpt
    );
    // Killed at the cap long before the 60s budget.
    assert!(elapsed < Duration::from_secs(30), "took {elapsed:?}");
    // The error message itself stays bounded (excerpt, not the spam).
    assert!(err.stderr_excerpt.len() < 2048);
}

#[test]
fn backend_that_spams_stderr_keeps_a_bounded_excerpt() {
    let script =
        format!("head -c 3000000 /dev/zero | tr '\\0' 'e' >&2; echo '{DONE_PASS}'; exit 4");
    let (v, _) = run(&script, 30_000, &input_with_entities(0));
    assert_eq!(v.status, VerdictStatus::Error);
    let err = v.error.as_ref().unwrap();
    assert_eq!(err.kind, ErrorKind::Crash);
    assert!(err.stderr_excerpt.contains("exited with status 4"));
    assert!(
        err.stderr_excerpt.len() < 2048,
        "{}",
        err.stderr_excerpt.len()
    );
}

#[test]
fn backend_death_by_signal_is_a_crash_error_naming_the_signal() {
    let (v, _) = run("kill -SEGV $$", 10_000, &input_with_entities(0));
    assert_eq!(v.status, VerdictStatus::Error);
    let err = v.error.as_ref().unwrap();
    assert_eq!(err.kind, ErrorKind::Crash);
    assert!(
        err.stderr_excerpt.contains("signal 11"),
        "{}",
        err.stderr_excerpt
    );
}

#[test]
fn large_stdin_with_pre_read_output_flood_does_not_deadlock() {
    // ~20k entities => several MiB of stdin; the back-end writes 1 MiB to each pipe first.
    let input = input_with_entities(20_000);
    let script =
        format!("head -c 1048576 /dev/zero | tr '\\0' 'o' >&2; cat >/dev/null; echo '{DONE_PASS}'");
    let (v, elapsed) = run(&script, 30_000, &input);
    assert_eq!(v.status, VerdictStatus::Pass, "{v:#?}");
    assert_eq!(v.entities_evaluated, Some(20_000));
    assert!(elapsed < Duration::from_secs(25));
}

#[test]
fn backend_environment_is_scrubbed_of_ambient_variables() {
    // CARGO_PKG_NAME is exported by cargo to this test process; PATH must still be available.
    assert!(std::env::var_os("CARGO_PKG_NAME").is_some());
    let script = r#"printf '{"kind":"finding","entity_id":"e","message":"pkg=%s path=%s"}\n{"kind":"done","status":"fail"}\n' "${CARGO_PKG_NAME-unset}" "${PATH:+set}""#;
    let (v, _) = run(script, 10_000, &input_with_entities(0));
    assert_eq!(v.status, VerdictStatus::Fail, "{v:#?}");
    assert_eq!(v.findings[0].message, "pkg=unset path=set");
}
