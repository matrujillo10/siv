//! Unified subprocess runner (ADR-005 amendment 4).
//!
//! Every external program `siv` launches non-interactively — extractor hosts, formal back-ends,
//! `git` for package resolution, tool version probes — goes through [`run_subprocess`]. It is a
//! small leaf crate (no `siv-*` dependencies) so that `siv-pkg`, `siv-store`, `siv-runner` and
//! `siv-cli` can all depend on it without cycles.
//!
//! # Guarantees
//!
//! * **No pipe deadlocks.** `stdout` and `stderr` are drained by dedicated threads while `stdin` is
//!   written by another one, so a child that fills a pipe before it reads its input cannot wedge
//!   the host.
//! * **Reliable wall-clock timeout.** The child is spawned as the leader of a new process group
//!   (Unix). On timeout, on output overflow, **and after the leader exits**, the whole group is
//!   sent `SIGKILL`, so grandchildren (`sh -c 'sleep 999 &'`, interpreters' workers, …) never
//!   outlive the call. A descendant that deliberately escaped the group (`setsid`) and keeps an
//!   output pipe open cannot block the host either: pipe draining is abandoned after a short
//!   grace period and reported in [`SubprocessOutput::pipes_abandoned`]; such a run is never
//!   [`SubprocessOutput::success`], since its captured output may be incomplete.
//! * **Scrubbed environment.** The child starts from an *empty* environment; only the whitelist
//!   below plus whatever the caller names explicitly is forwarded, so ambient secrets
//!   (`AWS_*`, `GITHUB_TOKEN`, …) never reach extractors or back-ends.
//! * **Address-space limit.** `RLIMIT_AS` is applied before `exec` on Linux/BSD (default
//!   [`DEFAULT_ADDRESS_SPACE_LIMIT_BYTES`], clamped to the inherited hard limit). It is **not**
//!   applied on macOS (the kernel does not honour `RLIMIT_AS` there) or on Windows, and a failing
//!   `setrlimit` is ignored: the limit degrades to "off", it never makes a launch fail.
//!   [`SubprocessOutput::address_space_limit`] reports whether it was applied.
//! * **Bounded capture.** `stdout` is capped at [`SubprocessSpec::max_stdout_bytes`]; exceeding it
//!   kills the child (an output flood is a fatal condition for every caller) and sets
//!   [`SubprocessOutput::output_limit_exceeded`]. `stderr` is capped at
//!   [`SubprocessSpec::max_stderr_bytes`] (excess is drained and discarded) and a visible
//!   truncation marker is appended. Truncation never splits a UTF-8 character.
//!
//! # Environment whitelist
//!
//! Forwarded from the parent environment when present:
//!
//! | Variable(s) | Why |
//! |---|---|
//! | `PATH` | locate interpreters and tools |
//! | `HOME` | tool caches / config (`git`, `semgrep`, `pip`, …) |
//! | `LANG`, `LANGUAGE`, `LC_*`, `TZ` | locale / time zone so tool output is stable |
//! | `TMPDIR`, `TEMP`, `TMP` | scratch space |
//! | `SIV_*` | `siv`'s own documented knobs (`SIV_AST_GREP`, `SIV_SCIP_INDEX`, `SIV_SEMGREP`, …) |
//! | `SYSTEMROOT`, `SYSTEMDRIVE`, `WINDIR`, `PATHEXT`, `COMSPEC`, `USERPROFILE` | required to start any process on Windows |
//!
//! Callers extend it per use ([`EnvPolicy`]), and operators can forward more names with the
//! comma-separated `SIV_SUBPROCESS_ENV_PASSTHROUGH` variable (e.g.
//! `SIV_SUBPROCESS_ENV_PASSTHROUGH=VIRTUAL_ENV,LD_LIBRARY_PATH`).
//!
//! # Memory limit knob
//!
//! `SIV_SUBPROCESS_MEMORY_LIMIT_MB` overrides the default for [`AddressSpaceLimit::Default`]
//! (`0` disables the limit). JVM/Node based tools reserve large virtual ranges; raise or disable
//! the limit for them.

mod verifier;
pub use verifier::{ResolvedPart, VerifierPart};

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Default `RLIMIT_AS` for children: 8 GiB of virtual address space.
pub const DEFAULT_ADDRESS_SPACE_LIMIT_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// Default cap on captured `stdout` (128 MiB).
pub const DEFAULT_MAX_STDOUT_BYTES: usize = 128 * 1024 * 1024;
/// Default cap on captured `stderr` (256 KiB).
pub const DEFAULT_MAX_STDERR_BYTES: usize = 256 * 1024;
/// Environment variable overriding the default address-space limit, in MiB (`0` = unlimited).
pub const ENV_MEMORY_LIMIT_MB: &str = "SIV_SUBPROCESS_MEMORY_LIMIT_MB";
/// Environment variable naming extra variables to forward, comma separated.
pub const ENV_PASSTHROUGH: &str = "SIV_SUBPROCESS_ENV_PASSTHROUGH";

/// How long to wait for the output pipes to reach EOF once the process group is gone.
const PIPE_DRAIN_GRACE: Duration = Duration::from_secs(2);

const BASE_ENV_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "PATHEXT",
    "COMSPEC",
    "USERPROFILE",
];
/// Forwarded even without pass_env and included in extractor cache keys.
pub const LOCALE_ENV_NAMES: &[&str] = &["LANG", "LANGUAGE", "TZ"];
pub const BASE_ENV_PREFIXES: &[&str] = &["LC_", "SIV_"];

/// Which variables the child receives. The base whitelist (module docs) always applies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvPolicy {
    /// Additional variable names forwarded from the parent environment when set.
    pub pass_names: Vec<String>,
    /// Additional name prefixes forwarded from the parent environment (e.g. `"GIT_"`).
    pub pass_prefixes: Vec<String>,
    /// Variables set explicitly (override anything forwarded).
    pub set: Vec<(OsString, OsString)>,
}

impl EnvPolicy {
    /// Forwards `names` from the parent environment in addition to the base whitelist.
    pub fn pass<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.pass_names.extend(names.into_iter().map(Into::into));
        self
    }

    /// Forwards every parent variable starting with one of `prefixes`.
    pub fn pass_prefix<I, S>(mut self, prefixes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.pass_prefixes
            .extend(prefixes.into_iter().map(Into::into));
        self
    }

    /// Sets `key=value` in the child regardless of the parent environment.
    pub fn set(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.set.push((key.into(), value.into()));
        self
    }
}

/// Address-space (`RLIMIT_AS`) policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AddressSpaceLimit {
    /// [`DEFAULT_ADDRESS_SPACE_LIMIT_BYTES`], unless `SIV_SUBPROCESS_MEMORY_LIMIT_MB` overrides it.
    #[default]
    Default,
    /// Exactly this many bytes.
    Bytes(u64),
    /// No limit.
    Unlimited,
}

impl AddressSpaceLimit {
    /// Resolves to a concrete byte limit (`None` = unlimited).
    pub fn resolve(self) -> Option<u64> {
        match self {
            Self::Bytes(b) => Some(b),
            Self::Unlimited => None,
            Self::Default => match std::env::var(ENV_MEMORY_LIMIT_MB)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
            {
                Some(0) => None,
                Some(mb) => Some(mb.saturating_mul(1024 * 1024)),
                None => Some(DEFAULT_ADDRESS_SPACE_LIMIT_BYTES),
            },
        }
    }

    /// `Some(mb)` → `Bytes`, `Some(0)` → `Unlimited`, `None` → `Default`.
    pub fn from_mb(mb: Option<u64>) -> Self {
        match mb {
            None => Self::Default,
            Some(0) => Self::Unlimited,
            Some(mb) => Self::Bytes(mb.saturating_mul(1024 * 1024)),
        }
    }
}

/// A subprocess invocation.
#[derive(Debug, Clone)]
pub struct SubprocessSpec {
    pub program: OsString,
    pub args: Vec<OsString>,
    /// Working directory (defaults to the parent's).
    pub cwd: Option<PathBuf>,
    /// Bytes written to the child's `stdin`, which is then closed.
    pub stdin: Vec<u8>,
    /// Wall-clock budget for the whole call.
    pub timeout: Duration,
    pub env: EnvPolicy,
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
    pub address_space_limit: AddressSpaceLimit,
}

impl SubprocessSpec {
    pub fn new<I, S>(program: impl Into<OsString>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Self {
            program: program.into(),
            args: args.into_iter().map(|a| a.as_ref().to_owned()).collect(),
            cwd: None,
            stdin: Vec::new(),
            timeout: Duration::from_secs(60),
            env: EnvPolicy::default(),
            max_stdout_bytes: DEFAULT_MAX_STDOUT_BYTES,
            max_stderr_bytes: DEFAULT_MAX_STDERR_BYTES,
            address_space_limit: AddressSpaceLimit::Default,
        }
    }

    /// Environment visible to the child after applying the launch policy.
    /// These values may contain secrets and should never be logged.
    pub fn child_environment(&self) -> Vec<(OsString, OsString)> {
        collect_env(
            &self.env,
            std::env::vars_os(),
            std::env::var(ENV_PASSTHROUGH).ok().as_deref(),
        )
    }

    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    pub fn stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = bytes.into();
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn env(mut self, env: EnvPolicy) -> Self {
        self.env = env;
        self
    }

    pub fn max_stdout_bytes(mut self, n: usize) -> Self {
        self.max_stdout_bytes = n;
        self
    }

    pub fn max_stderr_bytes(mut self, n: usize) -> Self {
        self.max_stderr_bytes = n;
        self
    }

    pub fn address_space_limit(mut self, limit: AddressSpaceLimit) -> Self {
        self.address_space_limit = limit;
        self
    }
}

/// Failures to *run* a subprocess at all (the program ran and failed → [`SubprocessOutput`]).
#[derive(Debug, thiserror::Error)]
pub enum SubprocessError {
    #[error("failed to launch '{}': {source}", .program.to_string_lossy())]
    Spawn {
        program: OsString,
        #[source]
        source: std::io::Error,
    },
    #[error("I/O error while supervising '{}': {source}", .program.to_string_lossy())]
    Io {
        program: OsString,
        #[source]
        source: std::io::Error,
    },
}

/// How the process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitOutcome {
    Code(i32),
    /// Terminated by a signal (Unix).
    Signal(i32),
    Unknown,
}

/// Structured result of [`run_subprocess`].
#[derive(Debug, Clone)]
pub struct SubprocessOutput {
    pub exit: ExitOutcome,
    /// The wall-clock budget ran out; the process group was killed.
    pub timed_out: bool,
    /// `stdout` exceeded [`SubprocessSpec::max_stdout_bytes`]; the process group was killed.
    pub output_limit_exceeded: bool,
    /// Captured `stdout` (at most `max_stdout_bytes`).
    pub stdout: Vec<u8>,
    /// Total bytes the child wrote to `stdout` as observed (may exceed `stdout.len()`).
    pub stdout_total_bytes: u64,
    /// Lossy-decoded `stderr`; ends with a `[stderr truncated ...]` marker when capped.
    pub stderr: String,
    pub stderr_truncated: bool,
    /// Wall-clock time from spawn until the call returned.
    pub elapsed: Duration,
    /// The `RLIMIT_AS` actually requested for the child, if any (see module docs).
    pub address_space_limit: Option<u64>,
    /// Output pipes were still open after the grace period (an escaped descendant holds them).
    pub pipes_abandoned: bool,
}

impl SubprocessOutput {
    /// Exited with status 0, within budget, without flooding `stdout`, and with every output pipe
    /// drained to EOF. Abandoned pipes mean an escaped descendant may still have been writing, so
    /// the captured output can be incomplete and is never trusted.
    pub fn success(&self) -> bool {
        self.exit == ExitOutcome::Code(0)
            && !self.timed_out
            && !self.output_limit_exceeded
            && !self.pipes_abandoned
    }

    /// `stdout` decoded lossily as UTF-8.
    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Human-readable description of why the run was not successful (empty on success).
    ///
    /// Mentions the address-space limit when the failure mode is compatible with an
    /// out-of-memory condition, so users know which knob to turn.
    pub fn failure_summary(&self) -> String {
        if self.success() {
            return String::new();
        }
        let mut s = if self.timed_out {
            format!(
                "timed out after {}ms (process group killed)",
                self.elapsed.as_millis()
            )
        } else if self.output_limit_exceeded {
            format!(
                "wrote more than the allowed stdout size ({} bytes); process group killed",
                self.stdout.len()
            )
        } else if self.pipes_abandoned && self.exit == ExitOutcome::Code(0) {
            "exited, but a descendant that left its process group kept the output pipes open; \
             the captured output may be incomplete and was discarded"
                .to_string()
        } else {
            match self.exit {
                ExitOutcome::Code(c) => format!("exited with status {c}"),
                ExitOutcome::Signal(n) => format!("killed by signal {n} ({})", signal_name(n)),
                ExitOutcome::Unknown => "terminated abnormally".to_string(),
            }
        };
        if !self.timed_out
            && !self.output_limit_exceeded
            && self.may_be_out_of_memory()
            && let Some(limit) = self.address_space_limit
        {
            s.push_str(&format!(
                "; an address-space limit of {} MiB was in effect and this looks like an out-of-memory failure \
                 (raise it with {ENV_MEMORY_LIMIT_MB}=<MiB>, 0 disables)",
                limit / (1024 * 1024)
            ));
        }
        s
    }

    fn may_be_out_of_memory(&self) -> bool {
        let sig = matches!(
            self.exit,
            ExitOutcome::Signal(6)
                | ExitOutcome::Signal(7)
                | ExitOutcome::Signal(9)
                | ExitOutcome::Signal(11)
        );
        let lower = self.stderr.to_ascii_lowercase();
        sig || lower.contains("memoryerror")
            || lower.contains("cannot allocate memory")
            || lower.contains("out of memory")
            || lower.contains("memory allocation")
    }
}

fn signal_name(n: i32) -> &'static str {
    match n {
        1 => "SIGHUP",
        2 => "SIGINT",
        6 => "SIGABRT",
        7 => "SIGBUS",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        15 => "SIGTERM",
        24 => "SIGXCPU",
        _ => "unknown signal",
    }
}

/// Trims `s` and caps it at `limit` bytes at the nearest UTF-8 character boundary, appending
/// `... (truncated)` when something was cut. Never panics on multi-byte text.
pub fn truncate_excerpt(s: &str, limit: usize) -> String {
    let t = s.trim();
    if t.len() <= limit {
        t.to_string()
    } else {
        format!("{}... (truncated)", &t[..t.floor_char_boundary(limit)])
    }
}

/// Applies the environment policy to a snapshot of the parent environment. Pure, so the
/// whitelist is unit-testable without touching the real process environment.
pub fn collect_env(
    policy: &EnvPolicy,
    parent: impl IntoIterator<Item = (OsString, OsString)>,
    passthrough_override: Option<&str>,
) -> Vec<(OsString, OsString)> {
    collect_env_inner(policy, parent, passthrough_override, cfg!(windows))
}

fn collect_env_inner(
    policy: &EnvPolicy,
    parent: impl IntoIterator<Item = (OsString, OsString)>,
    passthrough_override: Option<&str>,
    case_insensitive: bool,
) -> Vec<(OsString, OsString)> {
    let extra_names: Vec<String> = passthrough_override
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let mut out: Vec<(OsString, OsString)> = Vec::new();
    for (k, v) in parent {
        let Some(name) = k.to_str() else { continue };
        let matches = |cand: &str| {
            if case_insensitive {
                name.eq_ignore_ascii_case(cand)
            } else {
                name == cand
            }
        };
        let starts = |pre: &str| {
            if case_insensitive {
                name.get(..pre.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(pre))
            } else {
                name.starts_with(pre)
            }
        };
        let allowed = BASE_ENV_NAMES
            .iter()
            .chain(LOCALE_ENV_NAMES)
            .any(|n| matches(n))
            || BASE_ENV_PREFIXES.iter().any(|p| starts(p))
            || policy.pass_names.iter().any(|n| matches(n))
            || extra_names.iter().any(|n| matches(n))
            || policy.pass_prefixes.iter().any(|p| starts(p));
        if allowed {
            out.push((k, v));
        }
    }
    for (k, v) in &policy.set {
        out.retain(|(ek, _)| !env_key_eq(ek, k, case_insensitive));
        out.push((k.clone(), v.clone()));
    }
    out.sort();
    out
}

fn env_key_eq(a: &OsStr, b: &OsStr, case_insensitive: bool) -> bool {
    if case_insensitive {
        match (a.to_str(), b.to_str()) {
            (Some(sa), Some(sb)) => sa.eq_ignore_ascii_case(sb),
            _ => a == b,
        }
    } else {
        a == b
    }
}

#[derive(Default)]
struct Capture {
    buf: Vec<u8>,
    total: u64,
    overflow: bool,
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    cap: usize,
    shared: Arc<Mutex<Capture>>,
    overflow_flag: Option<Arc<AtomicBool>>,
    done: mpsc::Sender<()>,
) {
    thread::spawn(move || {
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let mut cap_state = shared.lock().unwrap_or_else(|e| e.into_inner());
                    cap_state.total += n as u64;
                    let room = cap.saturating_sub(cap_state.buf.len());
                    let take = room.min(n);
                    cap_state.buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        cap_state.overflow = true;
                        if let Some(flag) = &overflow_flag {
                            flag.store(true, Ordering::SeqCst);
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = done.send(());
    });
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(pgid) = i32::try_from(pid)
        && pgid > 0
    {
        // SAFETY: `kill(-pgid, SIGKILL)` signals the process group created by `process_group(0)`;
        // a stale/nonexistent group just yields ESRCH.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

fn exit_outcome(status: &ExitStatus) -> ExitOutcome {
    if let Some(c) = status.code() {
        return ExitOutcome::Code(c);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return ExitOutcome::Signal(sig);
        }
    }
    ExitOutcome::Unknown
}

/// Whether the platform honours `RLIMIT_AS` (see module docs).
const fn rlimit_as_supported() -> bool {
    cfg!(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))
}

fn stderr_text(cap: &mut Capture, max: usize) -> (String, bool) {
    let bytes = std::mem::take(&mut cap.buf);
    let truncated = cap.overflow || cap.total > max as u64;
    let text = match String::from_utf8(bytes) {
        Ok(s) => s,
        // A cap that falls inside a multi-byte sequence leaves an incomplete tail: drop it
        // instead of emitting a replacement character.
        Err(err) => {
            let valid_up_to = err.utf8_error().valid_up_to();
            let error_len = err.utf8_error().error_len();
            let bytes = err.into_bytes();
            if truncated && error_len.is_none() {
                String::from_utf8_lossy(&bytes[..valid_up_to]).into_owned()
            } else {
                String::from_utf8_lossy(&bytes).into_owned()
            }
        }
    };
    if truncated {
        (
            format!(
                "{text}\n[stderr truncated: showing first {} of {} bytes]",
                text.len(),
                cap.total
            ),
            true,
        )
    } else {
        (text, false)
    }
}

/// Resolves the executable [`run_subprocess`] launches for `spec`, without launching it.
///
/// The lookup uses the child's own view of the world: the `PATH` the scrubbed environment
/// forwards (after [`EnvPolicy`] and [`ENV_PASSTHROUGH`]), with relative `PATH` entries and a
/// program name that contains a path separator taken relative to [`SubprocessSpec::cwd`] (the
/// child changes directory before `exec`). The file must be executable. The parent's own `PATH`
/// is only the source of the child's when the policy does not override it.
///
/// A program that cannot be found fails like the spawn would: [`SubprocessError::Spawn`] with a
/// "not found" I/O error (`ENOENT`; a file that exists but is not executable is reported the
/// same way rather than as `EACCES`). The symlink chain is not followed: callers that need the
/// identity of the file canonicalize the returned path.
pub fn resolve_program(spec: &SubprocessSpec) -> Result<PathBuf, SubprocessError> {
    let env = spec.child_environment();
    let path = env
        .iter()
        .rev()
        .find(|(k, _)| {
            if cfg!(windows) {
                k.to_string_lossy().eq_ignore_ascii_case("PATH")
            } else {
                k == "PATH"
            }
        })
        .map(|(_, v)| v.clone())
        // With no `PATH` at all `execvp` falls back to the system default search path.
        .unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
    let cwd = spec
        .cwd
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    which::which_in(&spec.program, Some(path), cwd).map_err(|_| SubprocessError::Spawn {
        program: spec.program.clone(),
        // `ENOENT` / `ERROR_FILE_NOT_FOUND` are both 2: the exact error `spawn` reports.
        source: std::io::Error::from_raw_os_error(2),
    })
}

fn resolve_stop_flags(timed_out: bool, flooded: bool, out_overflow: bool) -> (bool, bool) {
    let output_limit_exceeded = flooded || out_overflow;
    (timed_out && !output_limit_exceeded, output_limit_exceeded)
}

/// Runs `spec` to completion under the guarantees documented at the crate level.
///
/// Returns `Err` only when the program cannot be launched or supervised; a program that runs and
/// fails (non-zero exit, signal, timeout, output flood) is an `Ok` [`SubprocessOutput`] the caller
/// maps to its own error (extractor failure, back-end `ERROR` verdict, …) — never to success.
pub fn run_subprocess(spec: &SubprocessSpec) -> Result<SubprocessOutput, SubprocessError> {
    let start = Instant::now();
    let io_err = |source| SubprocessError::Io {
        program: spec.program.clone(),
        source,
    };

    let env = spec.child_environment();
    let limit = if rlimit_as_supported() {
        spec.address_space_limit.resolve()
    } else {
        None
    };

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        if let Some(bytes) = limit {
            // SAFETY: the closure only calls async-signal-safe libc functions
            // (`getrlimit`/`setrlimit`) and allocates nothing.
            unsafe {
                cmd.pre_exec(move || {
                    apply_address_space_limit(bytes);
                    Ok(())
                });
            }
        }
    }
    let mut child = cmd.spawn().map_err(|source| SubprocessError::Spawn {
        program: spec.program.clone(),
        source,
    })?;
    let pid = child.id();

    // stdin: written on its own thread; a child that exits without reading just breaks the pipe.
    if let Some(mut stdin) = child.stdin.take() {
        let bytes = spec.stdin.clone();
        thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
            let _ = stdin.flush();
        });
    }

    let out_cap = Arc::new(Mutex::new(Capture::default()));
    let err_cap = Arc::new(Mutex::new(Capture::default()));
    let overflow_flag = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel();
    let mut readers = 0;
    if let Some(stdout) = child.stdout.take() {
        spawn_reader(
            stdout,
            spec.max_stdout_bytes,
            out_cap.clone(),
            Some(overflow_flag.clone()),
            done_tx.clone(),
        );
        readers += 1;
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_reader(
            stderr,
            spec.max_stderr_bytes,
            err_cap.clone(),
            None,
            done_tx.clone(),
        );
        readers += 1;
    }
    drop(done_tx);

    let deadline = start + spec.timeout;
    let mut timed_out = false;
    let mut flooded = false;
    let mut poll = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(source) => {
                kill_process_group(pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(io_err(source));
            }
        }
        if !flooded && overflow_flag.load(Ordering::SeqCst) {
            flooded = true;
            kill_process_group(pid);
            let _ = child.kill();
        }
        if Instant::now() >= deadline {
            if overflow_flag.load(Ordering::SeqCst) {
                flooded = true;
            }
            if !flooded {
                timed_out = true;
            }
            kill_process_group(pid);
            let _ = child.kill();
            match child.wait() {
                Ok(status) => break status,
                Err(source) => return Err(io_err(source)),
            }
        }
        thread::sleep(poll);
        poll = (poll * 2).min(Duration::from_millis(10));
    };
    // The leader is gone; make sure no descendant outlives the call (and keeps pipes open).
    kill_process_group(pid);

    let mut pipes_abandoned = false;
    let drain_deadline = Instant::now() + PIPE_DRAIN_GRACE;
    for _ in 0..readers {
        let wait = drain_deadline.saturating_duration_since(Instant::now());
        if done_rx.recv_timeout(wait).is_err() {
            pipes_abandoned = true;
            break;
        }
    }

    let mut out = out_cap.lock().unwrap_or_else(|e| e.into_inner());
    let mut err = err_cap.lock().unwrap_or_else(|e| e.into_inner());
    let (stderr, stderr_truncated) = stderr_text(&mut err, spec.max_stderr_bytes);
    let (timed_out, output_limit_exceeded) = resolve_stop_flags(timed_out, flooded, out.overflow);
    Ok(SubprocessOutput {
        exit: exit_outcome(&status),
        timed_out,
        output_limit_exceeded,
        stdout: std::mem::take(&mut out.buf),
        stdout_total_bytes: out.total,
        stderr,
        stderr_truncated,
        elapsed: start.elapsed(),
        address_space_limit: limit,
        pipes_abandoned,
    })
}

#[cfg(unix)]
fn apply_address_space_limit(bytes: u64) {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    // SAFETY: plain syscalls on a stack-allocated struct; errors are deliberately ignored so an
    // unsupported/denied limit degrades to "no limit" instead of failing the launch.
    unsafe {
        let mut current: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_AS, &mut current) != 0 {
            return;
        }
        let want = bytes as libc::rlim_t;
        let new = libc::rlimit {
            rlim_cur: if current.rlim_max != libc::RLIM_INFINITY && want > current.rlim_max {
                current.rlim_max
            } else {
                want
            },
            rlim_max: current.rlim_max,
        };
        let _ = libc::setrlimit(libc::RLIMIT_AS, &new);
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    )))]
    let _ = bytes;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> OsString {
        OsString::from(s)
    }

    #[test]
    fn env_whitelist_drops_secrets_and_keeps_base_vars() {
        let parent = vec![
            (os("PATH"), os("/usr/bin")),
            (os("HOME"), os("/home/u")),
            (os("LC_ALL"), os("C")),
            (os("LANG"), os("C")),
            (os("SIV_AST_GREP"), os("/x/sg")),
            (os("AWS_SECRET_ACCESS_KEY"), os("hunter2")),
            (os("GITHUB_TOKEN"), os("ghp_x")),
            (os("PYTHONPATH"), os("/evil")),
        ];
        let out = collect_env(&EnvPolicy::default(), parent, None);
        let names: Vec<_> = out.iter().map(|(k, _)| k.to_str().unwrap()).collect();
        assert_eq!(
            names,
            vec!["HOME", "LANG", "LC_ALL", "PATH", "SIV_AST_GREP"]
        );
    }

    #[test]
    fn env_policy_extends_whitelist_and_set_overrides() {
        let parent = vec![
            (os("GIT_SSH_COMMAND"), os("ssh -i k")),
            (os("HTTPS_PROXY"), os("http://p")),
            (os("TOKEN"), os("t")),
            (os("FROM_OPERATOR"), os("1")),
        ];
        let policy = EnvPolicy::default()
            .pass(["HTTPS_PROXY"])
            .pass_prefix(["GIT_"])
            .set("TOKEN", "explicit");
        let out = collect_env(&policy, parent, Some("FROM_OPERATOR, ,NOPE"));
        let map: std::collections::BTreeMap<_, _> = out
            .iter()
            .map(|(k, v)| (k.to_str().unwrap(), v.to_str().unwrap()))
            .collect();
        assert_eq!(map["GIT_SSH_COMMAND"], "ssh -i k");
        assert_eq!(map["HTTPS_PROXY"], "http://p");
        assert_eq!(map["FROM_OPERATOR"], "1");
        assert_eq!(map["TOKEN"], "explicit");
    }

    #[test]
    fn truncate_excerpt_is_char_safe() {
        assert_eq!(truncate_excerpt("  boom \n", 1024), "boom");
        let s = format!("x{}", "é".repeat(2000));
        let out = truncate_excerpt(&s, 1024);
        let body = out.strip_suffix("... (truncated)").unwrap();
        assert!(body.len() <= 1024);
        assert!(body.ends_with('é'));
    }

    #[test]
    fn stderr_cap_never_splits_a_character() {
        let mut cap = Capture {
            buf: "aé".as_bytes()[..2].to_vec(), // 'a' + first byte of 'é'
            total: 10,
            overflow: true,
        };
        let (text, truncated) = stderr_text(&mut cap, 2);
        assert!(truncated);
        assert!(text.starts_with("a\n[stderr truncated"), "{text:?}");
        assert!(!text.contains('\u{fffd}'));
    }

    #[test]
    fn env_policy_set_replaces_case_insensitively_on_windows_semantics() {
        let parent = vec![
            (os("Path"), os("C:\\old")),
            (os("SIV_TEST"), os("from_parent")),
        ];
        let policy = EnvPolicy::default()
            .pass(["Path"])
            .set("PATH", "C:\\new")
            .set("siv_test", "one")
            .set("SIV_TEST", "two");
        let win = collect_env_inner(&policy, parent.clone(), None, true);
        assert_eq!(
            win,
            vec![(os("PATH"), os("C:\\new")), (os("SIV_TEST"), os("two"))]
        );

        let unix = collect_env_inner(&policy, parent, None, false);
        assert_eq!(
            unix,
            vec![
                (os("PATH"), os("C:\\new")),
                (os("Path"), os("C:\\old")),
                (os("SIV_TEST"), os("two")),
                (os("siv_test"), os("one")),
            ]
        );
    }

    #[test]
    fn overflow_never_reports_timed_out() {
        assert_eq!(resolve_stop_flags(true, true, false), (false, true));
        assert_eq!(resolve_stop_flags(true, false, true), (false, true));
        assert_eq!(resolve_stop_flags(false, true, false), (false, true));
        assert_eq!(resolve_stop_flags(true, false, false), (true, false));
        assert_eq!(resolve_stop_flags(false, false, false), (false, false));
    }

    #[test]
    fn address_space_limit_from_mb() {
        assert_eq!(AddressSpaceLimit::from_mb(None), AddressSpaceLimit::Default);
        assert_eq!(
            AddressSpaceLimit::from_mb(Some(0)),
            AddressSpaceLimit::Unlimited
        );
        assert_eq!(
            AddressSpaceLimit::from_mb(Some(2)),
            AddressSpaceLimit::Bytes(2 * 1024 * 1024)
        );
    }
}
