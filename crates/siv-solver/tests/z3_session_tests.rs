//! Robustness of the interactive Z3 session (ADR-003 / ADR-008, "Solver process robustness"):
//! per-query timeout, host-side watchdog, solver crashes, bounded error buffers and attributed
//! `(error ...)` replies. Fake solvers are `sh` scripts; the timeout tests also run real Z3.

#![cfg(unix)]

use siv_ir::ast::Declaration;
use siv_lang::{parse_file, typecheck_files};
use siv_solver::z3::{SatStatus, Z3Session};
use siv_solver::{
    FindingKind, SolverConfig, SolverError, VerificationLevel, analyze_model, merge_l0_package,
};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

fn require_z3() -> bool {
    if std::env::var("SIV_SKIP_Z3").as_deref() == Ok("1") {
        eprintln!("SKIPPED: SIV_SKIP_Z3=1 set");
        return false;
    }
    let available = Command::new("z3")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !available {
        panic!(
            "z3 binary not found in PATH (install z3, or set SIV_SKIP_Z3=1 to explicitly skip solver tests locally)"
        );
    }
    true
}

/// Writes an executable fake solver and returns its path.
fn fake_solver(name: &str, script: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("siv_z3sess_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("fake_z3.sh");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn cfg_for(binary: &str, timeout_ms: u64) -> SolverConfig {
    SolverConfig {
        binary: binary.to_string(),
        scope: 2,
        timeout_ms,
    }
}

/// Starts a session, retrying the (rare, parallel-test) `ETXTBSY` race on freshly written scripts.
fn start(cfg: &SolverConfig) -> Z3Session {
    let mut last = None;
    for _ in 0..20 {
        match Z3Session::start(cfg) {
            Ok(s) => return s,
            Err(e) if e.to_string().contains("busy") => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("start failed: {e}"),
        }
    }
    panic!("start failed: {:?}", last);
}

fn php(holes: usize) -> String {
    // Pigeonhole principle with `holes + 1` pigeons: unsat, but exponentially hard for CDCL.
    let mut s = String::new();
    for p in 0..=holes {
        for h in 0..holes {
            s.push_str(&format!("(declare-const p{p}_{h} Bool)\n"));
        }
    }
    for p in 0..=holes {
        let any: Vec<String> = (0..holes).map(|h| format!("p{p}_{h}")).collect();
        s.push_str(&format!("(assert (or {}))\n", any.join(" ")));
    }
    for h in 0..holes {
        for a in 0..=holes {
            for b in (a + 1)..=holes {
                s.push_str(&format!("(assert (not (and p{a}_{h} p{b}_{h})))\n"));
            }
        }
    }
    s
}

#[test]
fn hard_query_with_tiny_timeout_is_unknown_and_the_session_stays_usable() {
    if !require_z3() {
        return;
    }
    let mut z3 = start(&cfg_for("z3", 200));
    z3.send("(set-option :produce-models true)").unwrap();
    z3.push().unwrap();
    z3.send(&php(12)).unwrap();
    let t = Instant::now();
    let status = z3.check_sat().unwrap();
    let took = t.elapsed();
    assert_eq!(status, SatStatus::Unknown, "a timed-out query is `unknown`");
    assert!(
        took < Duration::from_millis(3000),
        "per-query timeout (200ms) must bound the query, took {took:?}"
    );
    // The same session answers the next, easy, query after the timed-out one.
    z3.pop().unwrap();
    z3.send("(declare-const q Int)\n(assert (> q 3))").unwrap();
    assert_eq!(z3.check_sat().unwrap(), SatStatus::Sat);
    assert_eq!(
        z3.get_values(&["q".to_string()]).unwrap()["q"]
            .parse::<i64>()
            .map(|v| v > 3),
        Ok(true)
    );
}

#[test]
fn timeout_applies_to_every_query_not_to_the_whole_session() {
    if !require_z3() {
        return;
    }
    // Several quick queries whose total exceeds the per-query timeout must still all succeed
    // (the old process-level `-T` bounded the whole session).
    let mut z3 = start(&cfg_for("z3", 1000));
    z3.send("(declare-const x Int)").unwrap();
    for i in 0..30 {
        z3.push().unwrap();
        z3.send(&format!("(assert (> x {i}))")).unwrap();
        assert_eq!(z3.check_sat().unwrap(), SatStatus::Sat);
        z3.pop().unwrap();
    }
}

#[test]
fn analyzer_reports_inconclusive_when_real_z3_times_out() {
    if !require_z3() {
        return;
    }
    // A 1 ms budget on a non-trivial encoding: every query that is not answered in time is
    // `unknown`, which must surface as an Inconclusive (Error) finding, never as a clean pass.
    let src = r#"
metamodel M { entity S { a: Int b: Int c: Int } }
rule m.r1 on M {
  summary "s"
  docs "d.md"
  invariant { for x: S, y: S assert x.a + y.b != y.c + x.b or x.c > 3 }
}
rule m.r2 on M {
  summary "s"
  docs "d.md"
  invariant { assert sum(x.a for x: S) >= min(x.b for x: S) and max(x.c for x: S) < 1000 }
}
"#;
    let file = parse_file("t.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    let cfg = SolverConfig {
        scope: 9,
        timeout_ms: 1,
        ..Default::default()
    };
    let report = analyze_model(&merged, VerificationLevel::L0, &cfg).unwrap();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::Inconclusive),
        "a 1ms budget must produce Inconclusive findings: {report:#?}"
    );
    assert!(report.has_errors() && report.has_failures(false));
}

#[test]
fn silent_solver_is_killed_by_the_watchdog() {
    let bin = fake_solver("silent", "#!/bin/sh\nexec sleep 60\n");
    let mut z3 = start(&cfg_for(bin.to_str().unwrap(), 100));
    let watchdog = z3.watchdog_ms();
    assert!(watchdog >= 2100, "timeout plus grace: {watchdog}");
    z3.send("(declare-const x Int)").unwrap();
    let t = Instant::now();
    let err = z3.check_sat().unwrap_err();
    let took = t.elapsed();
    assert!(
        matches!(err, SolverError::Unresponsive { .. }),
        "expected Unresponsive, got {err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("did not answer") && msg.contains("killed") && msg.contains("check-sat"),
        "{msg}"
    );
    assert!(
        took >= Duration::from_millis(watchdog - 100)
            && took < Duration::from_millis(watchdog + 3000),
        "watchdog must fire at ~{watchdog}ms, fired after {took:?}"
    );
    // The dead session fails fast and clearly instead of hanging again.
    let t = Instant::now();
    let again = z3.check_sat().unwrap_err().to_string();
    assert!(again.contains("already failed"), "{again}");
    assert!(t.elapsed() < Duration::from_millis(500));
}

#[test]
fn solver_that_stops_reading_stdin_cannot_block_the_host() {
    let bin = fake_solver("deaf", "#!/bin/sh\nexec sleep 60\n");
    let mut z3 = start(&cfg_for(bin.to_str().unwrap(), 100));
    // 8 MiB is far beyond the pipe buffer: a blocking write would hang here forever.
    let big = format!("(assert (> x 0)) ; {}\n", "x".repeat(8 * 1024 * 1024));
    let t = Instant::now();
    z3.send(&big).unwrap();
    assert!(t.elapsed() < Duration::from_secs(2), "send must not block");
    let err = z3.check_sat().unwrap_err();
    assert!(matches!(err, SolverError::Unresponsive { .. }), "{err:?}");
}

#[test]
fn analyzer_never_hangs_on_a_solver_that_never_answers() {
    let bin = fake_solver("analyze_silent", "#!/bin/sh\nexec sleep 60\n");
    let src = "metamodel M { entity X { v: Int } }\nrule m.pos on M {\n  summary \"p\"\n  docs \"d.md\"\n  invariant { for x: X assert x.v > 0 }\n}\n";
    let file = parse_file("t.siv", src).unwrap();
    assert!(matches!(file.declarations[1], Declaration::Rule(_)));
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    let cfg = cfg_for(bin.to_str().unwrap(), 100);
    let t = Instant::now();
    let err = analyze_model(&merged, VerificationLevel::L0, &cfg).unwrap_err();
    assert!(matches!(err, SolverError::Unresponsive { .. }), "{err:?}");
    assert!(t.elapsed() < Duration::from_secs(10));
}

#[test]
fn missing_explicit_solver_path_is_unavailable() {
    let bin = fake_solver("absent_path", "#!/bin/sh\nexit 127\n");
    std::fs::remove_file(&bin).unwrap();
    let name = bin.to_str().unwrap();
    let err = Z3Session::start(&cfg_for(name, 1000))
        .err()
        .expect("missing solver");
    assert!(
        matches!(&err, SolverError::SolverUnavailable { binary, .. } if binary == name),
        "{err:?}"
    );
    assert!(err.to_string().contains(name));
}

#[test]
fn solver_exiting_127_retains_its_name_and_crash_category() {
    let bin = fake_solver(
        "present127",
        r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in
        *'(check-sat)'*) echo controlled-solver-stop >&2; exit 127 ;;
    esac
done
exit 85
"#,
    );
    let name = bin.to_str().unwrap();
    let mut session = start(&cfg_for(name, 1000));
    let err = session.check_sat().unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, SolverError::Crashed { .. }), "{msg}");
    assert!(
        msg.contains(name) && msg.contains("exit status: 127"),
        "{msg}"
    );
    assert!(
        msg.contains("controlled-solver-stop") && !msg.contains("not found"),
        "{msg}"
    );
}

#[test]
fn solver_dying_mid_session_is_reported_with_status_and_stderr() {
    let script = "#!/bin/sh\nn=0\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *'(check-sat)'*)\n      n=$((n+1))\n      if [ \"$n\" -eq 1 ]; then echo sat; else echo 'z3 internal error: segfault-ish' >&2; exit 3; fi ;;\n  esac\ndone\n";
    let bin = fake_solver("dies", script);
    let mut z3 = start(&cfg_for(bin.to_str().unwrap(), 1000));
    assert_eq!(z3.check_sat().unwrap(), SatStatus::Sat);
    let err = z3.check_sat().unwrap_err();
    assert!(matches!(err, SolverError::Crashed { .. }), "{err:?}");
    let msg = err.to_string();
    assert!(msg.contains("exit status: 3"), "{msg}");
    assert!(msg.contains("segfault-ish"), "stderr is surfaced: {msg}");
}

#[test]
fn inherited_stderr_cannot_block_crash_reporting() {
    let bin = fake_solver(
        "inherited_stderr",
        // Only the descendant keeps stderr open. Capture what is available and bound the wait.
        r#"#!/bin/sh
while IFS= read -r line; do
    [ "$line" = '(check-sat)' ] && break
done
echo sat
IFS= read -r line
echo 'before exit' >&2
sleep 3 >/dev/null &
exit 9
"#,
    );
    let mut z3 = start(&cfg_for(bin.to_str().unwrap(), 1000));
    assert_eq!(z3.check_sat().unwrap(), SatStatus::Sat);
    let t = Instant::now();
    let err = z3.check_sat().unwrap_err();
    assert!(matches!(err, SolverError::Crashed { .. }), "{err:?}");
    let msg = err.to_string();
    assert!(msg.contains("exit status: 9"), "{msg}");
    assert!(msg.contains("before exit"), "{msg}");
    assert!(msg.contains("stderr drain timed out"), "{msg}");
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "{msg} ({:?})",
        t.elapsed()
    );
}

#[test]
fn stdout_spam_is_reported_with_a_bounded_excerpt() {
    let bin = fake_solver(
        "stdout_spam",
        "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *'(check-sat)'*) yes 'garbage garbage garbage garbage' | head -n 200000 ;;\n  esac\ndone\n",
    );
    let mut z3 = start(&cfg_for(bin.to_str().unwrap(), 1000));
    let err = z3.check_sat().unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, SolverError::ProtocolError { .. }), "{msg}");
    assert!(msg.contains("garbage"), "{msg}");
    assert!(
        msg.len() < 1000,
        "excerpt must be bounded, got {} bytes",
        msg.len()
    );
}

#[test]
fn endless_line_without_newline_is_cut_off_instead_of_buffered() {
    let bin = fake_solver(
        "long_line",
        // 40 MB without a newline, above the 16 MiB per-line cap.
        "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *'(check-sat)'*) head -c 40000000 /dev/zero | tr '\\0' x ;;\n  esac\ndone\n",
    );
    let mut z3 = start(&cfg_for(bin.to_str().unwrap(), 5000));
    let err = z3.check_sat().unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, SolverError::ProtocolError { .. }), "{msg}");
    assert!(msg.contains("longer than"), "{msg}");
    assert!(
        msg.len() < 1500,
        "message must stay small: {} bytes",
        msg.len()
    );
}

#[test]
fn stderr_spam_is_captured_with_a_cap_on_a_utf8_boundary() {
    let bin = fake_solver(
        "stderr_spam",
        // ~6 MB of multi-byte text on stderr, then a clean crash.
        "#!/bin/sh\nyes 'ééééé ünïcödé' | head -c 6000000 >&2\nexit 7\n",
    );
    let mut z3 = start(&cfg_for(bin.to_str().unwrap(), 1000));
    let err = z3.check_sat().unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, SolverError::Crashed { .. }), "{msg}");
    assert!(msg.contains("exit status: 7"), "{msg}");
    assert!(msg.contains("[truncated"), "cap marker expected: {msg}");
    assert!(
        msg.len() < 4096,
        "stderr in the message is capped: {} bytes",
        msg.len()
    );
    assert!(
        !msg.contains('\u{FFFD}'),
        "a cut character must not leave garbage: {msg}"
    );
}

#[test]
fn error_replies_name_the_offending_command_and_are_bounded() {
    if !require_z3() {
        return;
    }
    let mut z3 = start(&cfg_for("z3", 1000));
    z3.send("(declare-const x Int)").unwrap();
    z3.send("(assert (> x 0))").unwrap();
    z3.send("(assert (> undeclared_symbol_xyz 1))").unwrap();
    z3.send("(assert (< x 10))").unwrap();
    let err = z3.check_sat().unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, SolverError::ProtocolError { .. }), "{msg}");
    assert!(msg.contains("(error"), "{msg}");
    assert!(
        msg.contains("while processing: (assert (> undeclared_symbol_xyz 1))"),
        "the offending command must be quoted: {msg}"
    );

    // A huge offending command is quoted truncated.
    let mut z3 = start(&cfg_for("z3", 1000));
    let long = format!("(assert (> undeclared_{} 1))", "y".repeat(50_000));
    z3.send(&long).unwrap();
    let msg = z3.check_sat().unwrap_err().to_string();
    assert!(msg.contains("undeclared_yyy"), "{msg}");
    assert!(msg.contains("[truncated"), "{msg}");
    assert!(msg.len() < 2000, "bounded message, got {} bytes", msg.len());
}

#[test]
fn get_value_agrees_with_get_model() {
    if !require_z3() {
        return;
    }
    let mut z3 = start(&cfg_for("z3", 1000));
    z3.send("(set-option :produce-models true)\n(declare-const a Int)\n(declare-const b Bool)\n(declare-const c Int)\n(assert (< a (- 3)))\n(assert (not b))\n(assert (> c 100))")
        .unwrap();
    assert_eq!(z3.check_sat().unwrap(), SatStatus::Sat);
    let full = z3.get_model_assignments().unwrap();
    let names: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
    let selective = z3.get_values(&names).unwrap();
    for n in &names {
        assert_eq!(selective[n], full[n], "symbol {n}");
    }
}

#[test]
fn get_value_must_return_every_requested_symbol() {
    if !require_z3() {
        return;
    }
    let mut z3 = start(&cfg_for("z3", 1000));
    z3.send("(set-option :produce-models true)\n(declare-const a Int)\n(declare-const b Bool)\n(assert (= a (- 7)))\n(assert b)")
        .unwrap();
    assert_eq!(z3.check_sat().unwrap(), SatStatus::Sat);
    let vals = z3.get_values(&["a".to_string(), "b".to_string()]).unwrap();
    assert_eq!(vals["a"], "-7");
    assert_eq!(vals["b"], "true");
    // An undeclared symbol is an error naming the command, never a silent default.
    let err = z3
        .get_values(&["nope".to_string()])
        .unwrap_err()
        .to_string();
    assert!(err.contains("get-value"), "{err}");
}

/// A recording proxy: logs every command sent to the real Z3 and forwards it.
fn recording_z3(name: &str) -> (PathBuf, PathBuf) {
    let log = std::env::temp_dir().join(format!("siv_z3sess_{}_{name}.log", std::process::id()));
    let _ = std::fs::remove_file(&log);
    let bin = fake_solver(
        name,
        &format!("#!/bin/sh\nexec tee '{}' | z3 \"$@\"\n", log.display()),
    );
    (bin, log)
}

const SYNTH_SRC: &str = r#"
metamodel M {
  entity X { v: Int  w?: Int  flag: Bool }
  entity Y { k: Int }
  subset Big of X
  relation X.uses(Y)
}
rule m.one on M {
  summary "s"
  docs "d.md"
  invariant { assert count(x: X) == 1 and count(y: Y) <= 1 }
}
rule m.pos on M {
  summary "s"
  docs "d.md"
  invariant { for x: X assert x.v > 0 }
}
"#;

fn synth_model() -> siv_solver::MergedModel {
    let file = parse_file("t.siv", SYNTH_SRC).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    merge_l0_package(&env, &[file]).unwrap()
}

fn get_value_symbols(log: &std::path::Path) -> (usize, Vec<Vec<String>>) {
    let text = std::fs::read_to_string(log).unwrap();
    let get_models = text.matches("(get-model)").count();
    let calls = text
        .lines()
        .filter(|l| l.starts_with("(get-value"))
        .map(|l| {
            l.trim_start_matches("(get-value (")
                .trim_end_matches("))")
                .split_whitespace()
                .map(String::from)
                .collect()
        })
        .collect();
    (get_models, calls)
}

#[test]
fn synthesis_requests_only_observable_symbols_in_a_deterministic_order() {
    if !require_z3() {
        return;
    }
    let model = synth_model();
    let mut logs = Vec::new();
    for run in 0..2 {
        let (bin, log) = recording_z3(&format!("synth_{run}"));
        let cfg = SolverConfig {
            binary: bin.to_string_lossy().into_owned(),
            scope: 3,
            timeout_ms: 10_000,
        };
        let models = siv_solver::synthesize_models(&model, 2, false, &cfg).unwrap();
        assert!(!models.is_empty());
        logs.push((models, log));
    }
    let (models, log) = &logs[0];
    let (get_models, calls) = get_value_symbols(log);
    assert_eq!(get_models, 0, "synthesis must not dump the whole model");
    assert!(
        calls.len() >= 2 * models.len(),
        "memberships then live details per model: {calls:?}"
    );
    // First call of every model: memberships only.
    let memberships = &calls[0];
    assert!(
        memberships.iter().all(|s| s.starts_with("in_")),
        "{memberships:?}"
    );
    assert_eq!(
        memberships.len(),
        3 * 3,
        "X, Y, Big at 3 slots: {memberships:?}"
    );
    // Second call: only the live slot (slot 0, by the prefix symmetry breaking) is detailed.
    let detail = &calls[1];
    assert!(detail.contains(&"attr_M.X_v_0".to_string()), "{detail:?}");
    assert!(detail.contains(&"has_M.X_w_0".to_string()), "{detail:?}");
    assert!(
        detail
            .iter()
            .all(|s| !s.ends_with("_1") && !s.ends_with("_2") || s.starts_with("rel_")),
        "attributes of non-live slots must not be requested: {detail:?}"
    );
    // Same model, same requests, byte for byte.
    let (_, calls_again) = get_value_symbols(&logs[1].1);
    assert_eq!(calls, calls_again, "request order must be deterministic");
    assert_eq!(
        logs[0].0.iter().map(|m| &m.assignments).collect::<Vec<_>>(),
        logs[1].0.iter().map(|m| &m.assignments).collect::<Vec<_>>()
    );
}

#[test]
fn synthesized_assignments_cover_live_slots_and_nothing_else() {
    if !require_z3() {
        return;
    }
    let model = synth_model();
    let cfg = cfg_for("z3", 10_000);
    let cfg = SolverConfig { scope: 3, ..cfg };
    let selective = siv_solver::synthesize_models(&model, 1, false, &cfg).unwrap();
    assert_eq!(selective.len(), 1);
    let a = &selective[0].assignments;
    assert_eq!(a.get("in_M.X_0").map(String::as_str), Some("true"));
    assert_eq!(a.get("in_M.X_1").map(String::as_str), Some("false"));
    assert!(a["attr_M.X_v_0"].parse::<i64>().unwrap() > 0, "{a:?}");
    assert!(
        a.contains_key("has_M.X_w_0") && a.contains_key("attr_M.X_flag_0"),
        "{a:?}"
    );
    assert!(
        !a.contains_key("attr_M.X_v_1"),
        "non-live slots are not requested: {a:?}"
    );
}

#[test]
fn check_sat_does_not_batch_trailing_set_option_and_handles_zero_timeout() {
    if !require_z3() {
        return;
    }
    for timeout_ms in [500u64, 0u64] {
        let (bin, log) = recording_z3(&format!("timeout_{timeout_ms}"));
        let mut z3 = start(&cfg_for(bin.to_str().unwrap(), timeout_ms));
        z3.send("(declare-const x Int)\n(assert (= x 1))").unwrap();
        assert_eq!(z3.check_sat().unwrap(), SatStatus::Sat);
        drop(z3);
        let sent = std::fs::read_to_string(&log).unwrap();
        assert!(
            !sent.contains("4294967295"),
            "check_sat must not batch trailing set-option u32::MAX: {sent}"
        );
        let expected_opt = format!("(set-option :timeout {timeout_ms})");
        let lines: Vec<&str> = sent.lines().collect();
        let opt_idx = lines
            .iter()
            .position(|l| *l == expected_opt)
            .unwrap_or_else(|| panic!("expected '{expected_opt}' in:\n{sent}"));
        assert_eq!(
            lines.get(opt_idx + 1).copied(),
            Some("(check-sat)"),
            "expected (check-sat) immediately after timeout option: {lines:?}"
        );
        assert_eq!(
            opt_idx + 2,
            lines.len(),
            "no trailing unread commands may follow (check-sat): {lines:?}"
        );
    }
}

#[test]
fn error_line_beyond_truncated_prelude_reports_truncated_prelude_line() {
    if !require_z3() {
        return;
    }
    let mut prelude = String::from("(set-option :produce-unsat-cores true)\n");
    for i in 0..1000 {
        prelude.push_str(&format!("(declare-const c{i} Int)\n"));
    }
    assert!(prelude.len() > 16 * 1024, "prelude must exceed 16KB");
    prelude.push_str("(assert (> undeclared_after_truncation 0))\n");
    let mut z3 = start(&cfg_for("z3", 1000));
    z3.send(&prelude).unwrap();
    let msg = z3.check_sat().unwrap_err().to_string();
    assert!(
        msg.contains("<truncated prelude line 1002>"),
        "expected truncated prelude line marker, got: {msg}"
    );
    assert!(
        !msg.contains("produce-unsat-cores"),
        "must not blame line 1 of prelude: {msg}"
    );
}
