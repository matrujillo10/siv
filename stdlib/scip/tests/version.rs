//! `siv doctor` probes the installed extractor with `--version`: it must answer without a payload.

use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn version_flag_prints_name_and_version_without_reading_stdin() {
    for flag in ["--version", "-V"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_siv-extract-scip"))
            .arg(flag)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Closing stdin without a payload would be a payload error for a normal run.
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("siv-extract-scip {}\n", env!("CARGO_PKG_VERSION"))
        );
        assert!(out.stderr.is_empty(), "{out:?}");
    }
}

#[test]
fn without_the_flag_an_empty_payload_still_fails_closed() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_siv-extract-scip"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty());
}
