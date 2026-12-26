//! ADR-005 Amendment 2: memory budget, deterministic WASI, trap-based timeouts.
//! Fixtures are `.wat` text (no `wasm32` target needed).

use siv_ir::backend::{BACKEND_SCHEMA_VERSION, BackendInput};
use siv_ir::manifest::BackendManifest;
use siv_ir::verdict::{BackendVerdict, ErrorKind, L2Tier, VerdictStatus};
use siv_runner::{WasmRunOptions, run_wasm_backend, run_wasm_backend_with};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const DONE_PASS_DATA: &str =
    r#"(data (i32.const 1024) "{\"kind\":\"done\",\"status\":\"pass\"}\n")"#;
const DONE_PASS_LEN: usize = 31;

/// `fd_write` plumbing shared by fixtures: iovec at 64 -> (1024, DONE_PASS_LEN).
fn emit_pass_prelude() -> String {
    format!(
        r#"(import "wasi_snapshot_preview1" "fd_write"
    (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 64) "\00\04\00\00\{len:02x}\00\00\00")
  {DONE_PASS_DATA}"#,
        len = DONE_PASS_LEN
    )
}

const EMIT_PASS: &str =
    "(drop (call $fd_write (i32.const 1) (i32.const 64) (i32.const 1) (i32.const 96)))";

fn temp_dir() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "siv_wasm_sandbox_{}_{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn input() -> BackendInput {
    BackendInput {
        schema_version: BACKEND_SCHEMA_VERSION,
        rule: "t.rule".into(),
        params: Default::default(),
        entities: vec![],
        relations: vec![],
    }
}

fn manifest(timeout_ms: u64, memory_limit_mb: Option<u64>) -> BackendManifest {
    let mut v = serde_json::json!({
        "id": "sandbox-test", "rule": "t.rule", "regime": "exact_static",
        "timeout_ms": timeout_ms, "kind": "programmatic", "entry": "b.wat",
    });
    if let Some(mb) = memory_limit_mb {
        v["memory_limit_mb"] = serde_json::json!(mb);
    }
    serde_json::from_value(v).expect("valid manifest")
}

fn run_wat(wat: &str, timeout_ms: u64, memory_limit_mb: Option<u64>) -> BackendVerdict {
    let dir = temp_dir();
    std::fs::write(dir.join("b.wat"), wat).unwrap();
    // No module cache: these tests are about execution semantics.
    let v = run_wasm_backend_with(
        &dir,
        &manifest(timeout_ms, memory_limit_mb),
        &input(),
        L2Tier::Empirical,
        &WasmRunOptions::default(),
    );
    let _ = std::fs::remove_dir_all(&dir);
    v
}

fn assert_error(v: &BackendVerdict, kind: ErrorKind, needle: &str) {
    assert_eq!(v.status, VerdictStatus::Error, "{v:#?}");
    let e = v.error.as_ref().expect("error detail");
    assert_eq!(e.kind, kind, "{e:#?}");
    assert!(
        e.stderr_excerpt.contains(needle),
        "expected {needle:?} in {:?}",
        e.stderr_excerpt
    );
    assert!(v.findings.is_empty());
}

// ---------------------------------------------------------------------------
// 1. Memory budget
// ---------------------------------------------------------------------------

#[test]
fn growing_memory_past_the_budget_is_a_memory_limit_error_not_a_host_failure() {
    // 1 MiB budget (16 pages); the guest asks for 1 + 1000 pages (~63 MiB).
    let wat = format!(
        r#"(module
  {}
  (func (export "_start")
    (drop (memory.grow (i32.const 1000)))
    {EMIT_PASS}))"#,
        emit_pass_prelude()
    );
    let v = run_wat(&wat, 5000, Some(1));
    assert_error(&v, ErrorKind::Crash, "memory limit exceeded");
    let msg = &v.error.as_ref().unwrap().stderr_excerpt;
    assert!(
        msg.contains("1 MiB") && msg.contains("memory_limit_mb"),
        "{msg}"
    );
}

#[test]
fn a_guest_that_survives_the_refused_growth_still_gets_no_verdict() {
    // `memory.grow` failing is normally reported to the guest as -1; this guest would carry on
    // and print PASS. A budget violation is an ERROR whatever the guest does next.
    let wat = format!(
        r#"(module
  {}
  (func (export "_start")
    (if (i32.eq (memory.grow (i32.const 1000)) (i32.const -1))
      (then {EMIT_PASS}))))"#,
        emit_pass_prelude()
    );
    assert_error(
        &run_wat(&wat, 5000, Some(1)),
        ErrorKind::Crash,
        "memory limit exceeded",
    );
}

#[test]
fn a_module_whose_initial_memory_exceeds_the_budget_is_a_memory_limit_error() {
    // 64 pages (4 MiB) declared up front, 1 MiB budget.
    let wat = r#"(module (memory 64) (func (export "_start")))"#;
    assert_error(
        &run_wat(wat, 5000, Some(1)),
        ErrorKind::Crash,
        "memory limit exceeded",
    );
}

#[test]
fn growth_within_the_budget_and_the_default_budget_work() {
    let wat = format!(
        r#"(module
  {}
  (func (export "_start")
    (if (i32.eq (memory.grow (i32.const 15)) (i32.const -1)) (then unreachable))
    {EMIT_PASS}))"#,
        emit_pass_prelude()
    );
    // 1 + 15 pages = exactly 1 MiB: allowed.
    assert_eq!(run_wat(&wat, 5000, Some(1)).status, VerdictStatus::Pass);
    // Default (256 MiB) budget: 16 MiB is fine.
    let bigger = wat.replace("(i32.const 15)", "(i32.const 255)");
    assert_eq!(run_wat(&bigger, 5000, None).status, VerdictStatus::Pass);
}

#[test]
fn default_budget_stops_a_runaway_allocation() {
    // Default 256 MiB = 4096 pages; ask for 5000.
    let wat =
        r#"(module (memory 1) (func (export "_start") (drop (memory.grow (i32.const 5000)))))"#;
    assert_error(
        &run_wat(wat, 5000, None),
        ErrorKind::Crash,
        "memory limit exceeded",
    );
}

#[test]
fn nonsensical_memory_limits_are_reported_not_applied() {
    let wat = r#"(module (func (export "_start")))"#;
    for mb in [0u64, 4097, u64::MAX / 2] {
        assert_error(
            &run_wat(wat, 5000, Some(mb)),
            ErrorKind::Crash,
            "memory_limit_mb",
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Deterministic WASI
// ---------------------------------------------------------------------------

/// The guest asserts everything it can observe from the host; any deviation traps, so a PASS
/// means: clocks read 0, `random_get` yields the documented fixed stream, no env vars, no args,
/// no preopened directories, and `poll_oneoff` (sleep) is refused instead of blocking.
fn observer_wat() -> String {
    format!(
        r#"(module
  (import "wasi_snapshot_preview1" "clock_time_get" (func $clock (param i32 i64 i32) (result i32)))
  (import "wasi_snapshot_preview1" "random_get" (func $random (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "environ_sizes_get" (func $env (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "args_sizes_get" (func $args (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_prestat_get" (func $prestat (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
  (import "wasi_snapshot_preview1" "poll_oneoff" (func $poll (param i32 i32 i32 i32) (result i32)))
  {}
  (func $expect_zero_clock (param $id i32)
    (if (call $clock (local.get $id) (i64.const 1) (i32.const 256)) (then (call $exit (i32.const 1))))
    (if (i64.ne (i64.load (i32.const 256)) (i64.const 0)) (then (call $exit (i32.const 2)))))
  (func (export "_start")
    ;; realtime (0) and monotonic (1) clocks are frozen at 0
    (call $expect_zero_clock (i32.const 0))
    (call $expect_zero_clock (i32.const 1))
    ;; random_get: the first 8 bytes of the fixed stream "siv-dete..."
    (if (call $random (i32.const 512) (i32.const 8)) (then (call $exit (i32.const 3))))
    (if (i64.ne (i64.load (i32.const 512)) (i64.const 0x0706050403020100)) (then (call $exit (i32.const 4))))
    ;; no environment, no arguments
    (if (call $env (i32.const 600) (i32.const 604)) (then (call $exit (i32.const 5))))
    (if (i32.ne (i32.load (i32.const 600)) (i32.const 0)) (then (call $exit (i32.const 6))))
    (if (call $args (i32.const 608) (i32.const 612)) (then (call $exit (i32.const 7))))
    (if (i32.ne (i32.load (i32.const 608)) (i32.const 0)) (then (call $exit (i32.const 8))))
    ;; no preopened directory at fd 3 (EBADF = 8)
    (if (i32.ne (call $prestat (i32.const 3) (i32.const 640)) (i32.const 8)) (then (call $exit (i32.const 9))))
    ;; a one-hour relative monotonic sleep: refused (ENOSYS = 52), not performed
    (i64.store (i32.const 2048) (i64.const 7))              ;; userdata
    (i32.store8 (i32.const 2056) (i32.const 0))             ;; tag: clock
    (i32.store (i32.const 2064) (i32.const 1))              ;; clock id: monotonic
    (i64.store (i32.const 2072) (i64.const 3600000000000))  ;; timeout: 1 h
    (if (i32.ne (call $poll (i32.const 2048) (i32.const 3072) (i32.const 1) (i32.const 3200))
                (i32.const 52))
      (then (call $exit (i32.const 10))))
    {EMIT_PASS}))"#,
        emit_pass_prelude()
    )
}

#[test]
fn guest_observes_only_the_documented_deterministic_environment() {
    let started = Instant::now();
    let v = run_wat(&observer_wat(), 5000, None);
    assert_eq!(v.status, VerdictStatus::Pass, "{v:#?}");
    assert!(
        started.elapsed().as_secs() < 4,
        "the one-hour sleep must not be performed"
    );
}

#[test]
fn identical_runs_produce_identical_outputs() {
    // The guest echoes what the clocks and the RNG return (low nibble of each byte as a letter
    // from 'A') into a finding message; two independent runs must agree byte for byte.
    const PREFIX: &str = r#"{"kind":"finding","entity_id":"e","message":""#;
    const SUFFIX: &str = "\"}\n";
    const DONE: &str = "{\"kind\":\"done\",\"status\":\"fail\"}\n";
    const N: usize = 24; // realtime 8 + monotonic 8 + random 8 bytes
    let esc = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    };
    let msg_at = 2048 + PREFIX.len();
    let finding_len = PREFIX.len() + N + SUFFIX.len();
    let done_at = 2048 + finding_len;
    let wat = format!(
        r#"(module
  (import "wasi_snapshot_preview1" "clock_time_get" (func $clock (param i32 i64 i32) (result i32)))
  (import "wasi_snapshot_preview1" "random_get" (func $random (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 2048) "{finding}")
  (data (i32.const {done_at}) "{done}")
  ;; two iovecs at 72: the finding line and the done line
  (data (i32.const 72) "{iov}")
  (func (export "_start") (local $i i32)
    (drop (call $clock (i32.const 0) (i64.const 1) (i32.const 304)))
    (drop (call $clock (i32.const 1) (i64.const 1) (i32.const 312)))
    (drop (call $random (i32.const 320) (i32.const 8)))
    (loop $l
      (i32.store8
        (i32.add (i32.const {msg_at}) (local.get $i))
        (i32.add (i32.const 65)
          (i32.and (i32.load8_u (i32.add (i32.const 304) (local.get $i))) (i32.const 15))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $l (i32.lt_u (local.get $i) (i32.const {N}))))
    (drop (call $fd_write (i32.const 1) (i32.const 72) (i32.const 1) (i32.const 96)))
    (drop (call $fd_write (i32.const 1) (i32.const 80) (i32.const 1) (i32.const 96)))))"#,
        finding = esc(&format!("{PREFIX}{}{SUFFIX}", ".".repeat(N))),
        done = esc(DONE),
        iov = [
            2048u32,
            finding_len as u32,
            done_at as u32,
            DONE.len() as u32
        ]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .map(|b| format!("\\{b:02x}"))
        .collect::<String>(),
    );
    let a = run_wat(&wat, 5000, None);
    let b = run_wat(&wat, 5000, None);
    assert_eq!(a.status, VerdictStatus::Fail, "{a:#?}");
    assert_eq!(a.findings.len(), 1);
    assert_eq!(
        a.findings, b.findings,
        "same input must give the same output"
    );
    // Clocks read 0 (16 x 'A'); `random_get` returns 0, 1, 2, ... (low nibbles 0..7 -> A..H).
    assert_eq!(a.findings[0].message, "AAAAAAAAAAAAAAAAABCDEFGH");
}

// ---------------------------------------------------------------------------
// 3. Timeouts and traps are told apart
// ---------------------------------------------------------------------------

#[test]
fn infinite_loop_is_a_timeout_error() {
    let started = Instant::now();
    let v = run_wat(
        r#"(module (func (export "_start") (loop $l (br $l))))"#,
        200,
        None,
    );
    assert_error(&v, ErrorKind::Timeout, "timeout");
    assert!(started.elapsed().as_secs() < 5, "must stop promptly");
    let e = v.error.unwrap();
    assert_eq!(e.timeout_ms, 200);
}

#[test]
fn traps_are_crashes_named_trap_and_never_timeouts() {
    let cases = [
        (
            r#"(module (func (export "_start") unreachable))"#,
            "unreachable",
        ),
        (
            r#"(module (memory 1) (func (export "_start") (drop (i32.load (i32.const 1000000)))))"#,
            "out of bounds",
        ),
        (
            r#"(module (func (export "_start") (drop (i32.div_u (i32.const 1) (i32.const 0)))))"#,
            "divide by zero",
        ),
        (
            r#"(module (func $r (call $r)) (func (export "_start") (call $r)))"#,
            "call stack exhausted",
        ),
    ];
    for (wat, what) in cases {
        let v = run_wat(wat, 5000, None);
        assert_error(&v, ErrorKind::Crash, "trap:");
        let msg = &v.error.as_ref().unwrap().stderr_excerpt;
        assert!(msg.starts_with("trap: "), "{msg}");
        assert!(msg.contains(what), "{what}: {msg}");
        assert!(!msg.contains("timeout"), "{msg}");
    }
}

#[test]
fn run_wasm_backend_default_options_still_run_a_module() {
    let dir = temp_dir();
    std::fs::write(
        dir.join("b.wat"),
        format!(
            r#"(module {} (func (export "_start") {EMIT_PASS}))"#,
            emit_pass_prelude()
        ),
    )
    .unwrap();
    let v = run_wasm_backend(&dir, &manifest(5000, None), &input(), L2Tier::Empirical);
    assert_eq!(v.status, VerdictStatus::Pass, "{v:#?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn linear_memory_budget_is_aggregate_at_instantiation_and_growth() {
    let probe = |extra: &str, code: &str| {
        let wat = format!(
            r#"(module {} {extra} (func (export "_start") {code} {EMIT_PASS}))"#,
            emit_pass_prelude()
        );
        run_wat(&wat, 5000, Some(1))
    };
    let exact = "(memory 5) (memory 5) (memory 5)";
    assert_eq!(probe(exact, "").status, VerdictStatus::Pass);
    assert_error(
        &probe("(memory 5) (memory 5) (memory 6)", ""),
        ErrorKind::Crash,
        "memory limit exceeded",
    );
    assert_error(
        &probe(exact, "(drop (memory.grow 1 (i32.const 1)))"),
        ErrorKind::Crash,
        "memory limit exceeded",
    );
    // The first grow exceeds its memory's own maximum and fails. No budget is
    // consumed. A second memory can still use the last page.
    let mixed = "(memory 5 5) (memory 5) (memory 4)";
    let code = "(drop (memory.grow 1 (i32.const 1))) (drop (memory.grow 2 (i32.const 1)))";
    assert_eq!(probe(mixed, code).status, VerdictStatus::Pass);
    assert_eq!(
        probe("(memory 1 2 shared)", "").status,
        VerdictStatus::Error
    );
}
