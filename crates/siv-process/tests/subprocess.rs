//! Behavioural tests for `run_subprocess` (Unix shells are used as deterministic test children).
#![cfg(unix)]

#[cfg(target_os = "linux")]
use siv_process::AddressSpaceLimit;
use siv_process::{EnvPolicy, ExitOutcome, SubprocessError, SubprocessSpec, run_subprocess};
use std::time::{Duration, Instant};

fn sh(script: &str) -> SubprocessSpec {
    SubprocessSpec::new("sh", ["-c", script]).timeout(Duration::from_secs(30))
}

#[cfg(target_os = "linux")]
fn pid_alive(pid: i32) -> bool {
    // A zombie (killed but not yet reaped by a lazy init) counts as dead.
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .map(|rest| !rest.trim_start().starts_with('Z'))
            .unwrap_or(false),
        Err(_) => false,
    }
}

#[cfg(target_os = "linux")]
fn wait_dead(pid: i32) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if !pid_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn large_output_on_both_pipes_while_writing_large_stdin_does_not_deadlock() {
    // The child fills both output pipes (2 MiB each, far above the 64 KiB pipe buffer) *before*
    // reading a single byte of its 8 MiB stdin: a sequential host would deadlock.
    // `n=$(wc -c) && printf '%d\n' "$n"` strips BSD `wc -c` leading spaces so stdout is
    // byte-identical on macOS and Linux while still propagating any non-zero exit from `head` or `wc`.
    let spec = sh(
        "head -c 2097152 /dev/zero && head -c 2097152 /dev/zero >&2 && n=$(wc -c) && printf '%d\\n' \"$n\"",
    )
    .stdin(vec![b'x'; 8 * 1024 * 1024])
    .timeout(Duration::from_secs(20));
    let out = run_subprocess(&spec).unwrap();
    assert!(out.success(), "{out:?}");
    assert!(!out.timed_out);
    assert_eq!(
        &out.stdout[2 * 1024 * 1024..],
        b"8388608\n",
        "child must see all of stdin"
    );
    assert_eq!(out.stdout_total_bytes as usize, 2 * 1024 * 1024 + 8);
    assert!(
        out.stderr_truncated,
        "2 MiB of stderr exceeds the 256 KiB cap"
    );
    let expected_stderr_marker = format!(
        "\n[stderr truncated: showing first {} of {} bytes]",
        siv_process::DEFAULT_MAX_STDERR_BYTES,
        2 * 1024 * 1024
    );
    assert!(
        out.stderr.ends_with(&expected_stderr_marker),
        "stderr truncation marker must report exact 2097152 total bytes; last_line={:?}",
        out.stderr.rsplit('\n').next()
    );

    // Verify that the `n=$(...) && printf` wrapper does NOT mask a failing command's exit status.
    let fail_spec = sh("n=$(exit 7) && printf '%d\\n' \"$n\"");
    let fail_out = run_subprocess(&fail_spec).unwrap();
    assert!(!fail_out.success(), "{fail_out:?}");
    assert_eq!(fail_out.exit, ExitOutcome::Code(7));
    assert!(fail_out.stdout.is_empty(), "{fail_out:?}");
}

#[test]
fn timeout_kills_the_whole_process_group_including_grandchildren() {
    let spec = sh("sleep 60 & echo $!; wait").timeout(Duration::from_millis(400));
    let started = Instant::now();
    let out = run_subprocess(&spec).unwrap();
    assert!(out.timed_out, "{out:?}");
    assert!(!out.success());
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(out.failure_summary().contains("timed out"));
    #[cfg(target_os = "linux")]
    {
        let pid: i32 = out.stdout_lossy().trim().parse().expect("grandchild pid");
        assert!(wait_dead(pid), "grandchild {pid} survived the timeout");
    }
}

#[test]
fn grandchildren_are_killed_when_the_leader_exits_normally() {
    let spec = sh("sleep 60 & echo $!; exit 0");
    let started = Instant::now();
    let out = run_subprocess(&spec).unwrap();
    assert!(out.success(), "{out:?}");
    // The leftover `sleep` inherited our pipes: without the group kill this would block ~60s.
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!out.pipes_abandoned);
    #[cfg(target_os = "linux")]
    {
        let pid: i32 = out.stdout_lossy().trim().parse().expect("grandchild pid");
        assert!(wait_dead(pid), "grandchild {pid} outlived its parent");
    }
}

#[test]
fn escaped_descendant_holding_the_pipe_cannot_hang_the_host() {
    // `setsid` moves the sleeper out of our process group; it keeps stdout open.
    if std::process::Command::new("setsid")
        .arg("--version")
        .output()
        .is_err()
    {
        return; // util-linux `setsid` not installed: nothing to test on this host
    }
    let spec = sh("setsid sleep 4 & sleep 0.3; exit 0");
    let started = Instant::now();
    let out = run_subprocess(&spec).unwrap();
    assert!(out.pipes_abandoned, "{out:?} {:?}", started.elapsed());
    // Exit 0 is not enough: the output may be incomplete, so the run is not a success.
    assert_eq!(out.exit, ExitOutcome::Code(0));
    assert!(!out.success(), "{out:?}");
    assert!(
        out.failure_summary().contains("output may be incomplete"),
        "{}",
        out.failure_summary()
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn environment_is_scrubbed_to_the_whitelist() {
    // cargo sets CARGO_PKG_NAME etc. for tests: they must not reach the child.
    assert!(std::env::var_os("CARGO_PKG_NAME").is_some());
    let spec = sh("echo \"pkg=${CARGO_PKG_NAME-unset}\"; echo \"path=${PATH:+set}\"; echo \"extra=${SIV_TEST_EXTRA-unset}\"")
        .env(EnvPolicy::default().set("SIV_TEST_EXTRA", "yes"));
    let out = run_subprocess(&spec).unwrap();
    assert!(out.success(), "{out:?}");
    let text = out.stdout_lossy();
    assert!(text.contains("pkg=unset"), "{text}");
    assert!(text.contains("path=set"), "{text}");
    assert!(text.contains("extra=yes"), "{text}");
}

#[test]
fn caller_can_forward_named_variables_from_the_parent() {
    // CARGO_MANIFEST_DIR is set by cargo and not in the base whitelist.
    let spec = sh("echo \"[${CARGO_MANIFEST_DIR-unset}]\"")
        .env(EnvPolicy::default().pass(["CARGO_MANIFEST_DIR"]));
    let out = run_subprocess(&spec).unwrap();
    assert!(
        !out.stdout_lossy().contains("[unset]"),
        "{}",
        out.stdout_lossy()
    );
}

#[test]
fn stdout_is_bounded_and_a_flood_kills_the_child_quickly() {
    // `yes` would write forever; the cap must stop it long before the 30s timeout.
    let spec = sh("yes 0123456789abcdef").max_stdout_bytes(1024 * 1024);
    let started = Instant::now();
    let out = run_subprocess(&spec).unwrap();
    assert!(out.output_limit_exceeded, "{out:?}");
    assert!(!out.success());
    assert!(!out.timed_out);
    assert_eq!(
        out.stdout.len(),
        1024 * 1024,
        "capture must stop at the cap"
    );
    assert!(out.stdout_total_bytes >= 1024 * 1024);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        out.failure_summary()
            .contains("more than the allowed stdout")
    );
}

#[test]
fn non_zero_exit_is_reported_with_stderr() {
    let out = run_subprocess(&sh("echo oops >&2; exit 7")).unwrap();
    assert_eq!(out.exit, ExitOutcome::Code(7));
    assert!(!out.success());
    assert_eq!(out.stderr.trim(), "oops");
    assert!(out.failure_summary().contains("exited with status 7"));
}

#[test]
fn signal_death_is_reported_as_a_signal() {
    let out = run_subprocess(&sh("kill -SEGV $$")).unwrap();
    assert_eq!(out.exit, ExitOutcome::Signal(11), "{out:?}");
    assert!(!out.success());
    assert!(out.failure_summary().contains("SIGSEGV"));
}

#[test]
fn missing_program_is_a_spawn_error() {
    let err = run_subprocess(&SubprocessSpec::new(
        "/nonexistent/siv-no-such-binary",
        ["x"],
    ))
    .unwrap_err();
    assert!(matches!(err, SubprocessError::Spawn { .. }), "{err}");
    assert!(err.to_string().contains("siv-no-such-binary"));
}

#[test]
fn child_that_never_reads_stdin_does_not_hang_the_host() {
    let spec = sh("exit 0").stdin(vec![0u8; 4 * 1024 * 1024]);
    let out = run_subprocess(&spec).unwrap();
    assert!(out.success(), "{out:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn address_space_limit_is_enforced_on_linux() {
    // 64 MiB of address space is below what python3 needs to even start; a tiny awk/sh program
    // that tries to allocate far more must fail instead of succeeding.
    let python = std::process::Command::new("python3")
        .arg("--version")
        .output();
    if python.is_err() {
        return;
    }
    let script = "x = bytearray(512 * 1024 * 1024); print('allocated')";
    let limited = SubprocessSpec::new("python3", ["-c", script])
        .address_space_limit(AddressSpaceLimit::Bytes(256 * 1024 * 1024))
        .timeout(Duration::from_secs(30));
    let out = run_subprocess(&limited).unwrap();
    assert!(
        !out.success(),
        "allocation beyond the limit must fail: {out:?}"
    );
    assert_eq!(out.address_space_limit, Some(256 * 1024 * 1024));
    assert!(
        out.failure_summary().contains("address-space limit"),
        "{}",
        out.failure_summary()
    );

    let unlimited = SubprocessSpec::new("python3", ["-c", script])
        .address_space_limit(AddressSpaceLimit::Unlimited)
        .timeout(Duration::from_secs(30));
    let out = run_subprocess(&unlimited).unwrap();
    assert!(out.success(), "{out:?}");
    assert_eq!(out.address_space_limit, None);
}

// ---------------------------------------------------------------------------
// `resolve_program` must pick exactly the file `run_subprocess` launches.
// ---------------------------------------------------------------------------

mod resolve {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("siv_resolve_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes `dir/name` printing `marker`, executable or not.
    fn tool(dir: &Path, name: &str, marker: &str, executable: bool) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\necho {marker}\n")).unwrap();
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    fn launched_marker(spec: &SubprocessSpec) -> String {
        let out = run_subprocess(spec).unwrap();
        assert!(out.success(), "{out:?}");
        out.stdout_lossy().trim().to_string()
    }

    fn with_path(spec: SubprocessSpec, path: &str) -> SubprocessSpec {
        spec.env(EnvPolicy::default().set("PATH", path))
    }

    #[test]
    fn a_bare_name_resolves_through_the_child_path_first_executable_wins() {
        let root = scratch("order");
        let (a, b) = (root.join("a"), root.join("b"));
        // `a/tool` is not executable, so `exec` skips it for `b/tool`; later `c/tool` is shadowed.
        tool(&a, "tool", "A", false);
        let want = tool(&b, "tool", "B", true);
        tool(&root.join("c"), "tool", "C", true);
        let path = std::env::join_paths([&a, &b, &root.join("c")]).unwrap();
        let spec = with_path(
            SubprocessSpec::new("tool", Vec::<&str>::new()),
            path.to_str().unwrap(),
        );
        let resolved = siv_process::resolve_program(&spec).unwrap();
        assert_eq!(resolved, want);
        assert_eq!(launched_marker(&spec), "B");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_parent_path_is_not_consulted_when_the_child_path_is_overridden() {
        let root = scratch("override");
        tool(&root.join("only"), "siv_resolve_unique_tool", "X", true);
        let spec = with_path(
            SubprocessSpec::new("siv_resolve_unique_tool", Vec::<&str>::new()),
            "/nonexistent-dir",
        );
        assert!(siv_process::resolve_program(&spec).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn relative_path_entries_and_relative_programs_follow_the_child_cwd() {
        let root = scratch("cwd");
        let want = tool(&root.join("bin"), "tool", "REL", true);
        let spec = with_path(SubprocessSpec::new("tool", Vec::<&str>::new()), "bin").cwd(&root);
        assert_eq!(
            siv_process::resolve_program(&spec).unwrap(),
            root.join("bin").join("tool")
        );
        assert_eq!(launched_marker(&spec), "REL");

        let spec = SubprocessSpec::new("./bin/tool", Vec::<&str>::new()).cwd(&root);
        let resolved = siv_process::resolve_program(&spec).unwrap();
        assert_eq!(
            resolved.canonicalize().unwrap(),
            want.canonicalize().unwrap()
        );
        assert_eq!(launched_marker(&spec), "REL");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unresolvable_program_fails_with_the_error_spawning_reports() {
        let spec = with_path(
            SubprocessSpec::new("siv-no-such-program", Vec::<&str>::new()),
            "/nonexistent-dir",
        );
        let resolve_err = siv_process::resolve_program(&spec).unwrap_err();
        let spawn_err = run_subprocess(&spec).unwrap_err();
        assert!(matches!(resolve_err, SubprocessError::Spawn { .. }));
        assert_eq!(resolve_err.to_string(), spawn_err.to_string());
    }
}

#[test]
fn stdout_flood_with_short_timeout_never_reports_timed_out() {
    let spec = sh("yes 0123456789abcdef")
        .max_stdout_bytes(1024)
        .timeout(Duration::from_millis(500));
    let out = run_subprocess(&spec).unwrap();
    assert!(!out.success(), "{out:?}");
    if out.output_limit_exceeded {
        assert!(
            !out.timed_out,
            "overflow must not be reported as timeout: {out:?}"
        );
    }
}
