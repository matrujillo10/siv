use crate::error::{Result, SolverError};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct SolverConfig {
    pub binary: String,
    pub scope: usize,
    pub timeout_ms: u64,
}

/// Smallest supported scope: the encoding unrolls quantifiers, counts and reachability over
/// `0..scope`, so an empty universe would produce ill-formed SMT (`(+ )`, undeclared `_step0_`).
pub const MIN_SCOPE: usize = 1;

impl SolverConfig {
    /// Resolve explicit relative paths against the selected verifier. Bare
    /// names retain PATH lookup, even when the project contains a file named z3.
    pub fn for_project(
        root: &std::path::Path,
        solver: &siv_ir::manifest::SolverRuntimeConfig,
    ) -> Result<Self> {
        let path = std::path::Path::new(&solver.binary);
        let binary = if path.is_relative()
            && path.parent().is_some_and(|p| !p.as_os_str().is_empty())
        {
            root.join(path)
                .into_os_string()
                .into_string()
                .map_err(|_| SolverError::SolverUnavailable {
                    binary: solver.binary.clone(),
                    detail: "project-relative solver path cannot be represented in UTF-8".into(),
                })?
        } else {
            solver.binary.clone()
        };
        Ok(Self {
            binary,
            scope: solver.default_scope,
            timeout_ms: solver.timeout_ms,
        })
    }

    /// Rejects configurations the encoder cannot represent (currently `scope < MIN_SCOPE`).
    pub fn validate(&self) -> Result<()> {
        if self.scope < MIN_SCOPE {
            return Err(SolverError::InvalidScope {
                scope: self.scope,
                min: MIN_SCOPE,
            });
        }
        Ok(())
    }
}

impl Default for SolverConfig {
    fn default() -> Self {
        Self {
            binary: "z3".to_string(),
            scope: 6,
            timeout_ms: 10_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SatStatus {
    Sat,
    Unsat,
    Unknown,
}

/// Longest single line accepted from the solver's stdout. A longer line is a protocol violation
/// (the session is killed), so a misbehaving solver cannot make `siv` buffer unbounded output.
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Longest multi-line s-expression response (`get-model`, `get-value`, `get-unsat-core`).
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
/// How much solver stderr is kept for diagnostics (the rest is drained and discarded).
const STDERR_CAP_BYTES: usize = 2048;
/// Longest excerpt of solver output or of a sent command quoted in an error message.
const EXCERPT_BYTES: usize = 400;
/// How much of each sent command (and in total) is remembered to attribute `(error ...)` replies.
const SENT_CMD_KEEP_BYTES: usize = 16 * 1024;
const SENT_LOG_KEEP_BYTES: usize = 256 * 1024;
/// Symbols requested per `(get-value ...)` command.
const GET_VALUE_CHUNK: usize = 1000;

/// Truncates `s` to at most `max` bytes on a UTF-8 character boundary, appending a marker that
/// states how much was dropped.
pub fn truncate_utf8(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...[truncated {} bytes]", &s[..end], s.len() - end)
}

/// Bounded capture of a byte stream: keeps the first `cap` bytes and counts the rest.
#[derive(Default)]
struct CappedBuf {
    bytes: Vec<u8>,
    dropped: usize,
}

impl CappedBuf {
    fn push(&mut self, chunk: &[u8]) {
        let room = STDERR_CAP_BYTES.saturating_sub(self.bytes.len());
        let take = room.min(chunk.len());
        self.bytes.extend_from_slice(&chunk[..take]);
        self.dropped += chunk.len() - take;
    }

    /// UTF-8 safe rendering (a character cut by the cap is dropped, invalid bytes are replaced).
    fn render(&self) -> String {
        let mut text = match std::str::from_utf8(&self.bytes) {
            Ok(s) => s.to_string(),
            Err(e) if e.error_len().is_none() => {
                String::from_utf8_lossy(&self.bytes[..e.valid_up_to()]).into_owned()
            }
            Err(_) => String::from_utf8_lossy(&self.bytes).into_owned(),
        };
        if self.dropped > 0 {
            text.push_str(&format!("...[truncated {} bytes]", self.dropped));
        }
        text.trim().to_string()
    }
}

enum Out {
    Line(String),
    /// A line exceeded [`MAX_LINE_BYTES`]; carries its beginning.
    TooLong(String),
    Eof,
    IoErr(String),
}

/// Reads one `\n`-terminated line holding at most `cap` bytes. An oversize line is reported as
/// soon as it exceeds the cap (without reading the rest of it).
fn read_capped_line<R: BufRead>(r: &mut R, cap: usize) -> std::io::Result<Out> {
    let mut line = Vec::new();
    loop {
        let (consumed, done) = {
            let buf = r.fill_buf()?;
            if buf.is_empty() {
                return Ok(if line.is_empty() {
                    Out::Eof
                } else {
                    Out::Line(String::from_utf8_lossy(&line).into_owned())
                });
            }
            match buf.iter().position(|b| *b == b'\n') {
                Some(i) => {
                    line.extend_from_slice(&buf[..i]);
                    (i + 1, true)
                }
                None => {
                    line.extend_from_slice(buf);
                    (buf.len(), false)
                }
            }
        };
        r.consume(consumed);
        if line.len() > cap {
            let head = &line[..cap.min(EXCERPT_BYTES)];
            return Ok(Out::TooLong(String::from_utf8_lossy(head).into_owned()));
        }
        if done {
            return Ok(Out::Line(String::from_utf8_lossy(&line).into_owned()));
        }
    }
}

fn spawn_stdout_reader(stdout: ChildStdout, max_line: usize) -> Receiver<Out> {
    // Bounded: a solver that floods stdout blocks on this queue instead of growing our memory.
    let (tx, rx) = mpsc::sync_channel(1024);
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let msg = read_capped_line(&mut reader, max_line)
                .unwrap_or_else(|e| Out::IoErr(e.to_string()));
            let stop = !matches!(msg, Out::Line(_));
            if tx.send(msg).is_err() || stop {
                break;
            }
        }
    });
    rx
}

fn spawn_stderr_drain(
    stderr: ChildStderr,
    done: Sender<std::io::Result<()>>,
) -> Arc<Mutex<CappedBuf>> {
    let buf = Arc::new(Mutex::new(CappedBuf::default()));
    let shared = Arc::clone(&buf);
    thread::spawn(move || {
        let mut stderr = stderr;
        let mut chunk = [0u8; 4096];
        let result = loop {
            match stderr.read(&mut chunk) {
                Ok(0) => break Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(e),
                Ok(n) => {
                    if let Ok(mut b) = shared.lock() {
                        b.push(&chunk[..n]);
                    }
                }
            }
        };
        let _ = done.send(result);
    });
    buf
}

/// Writes to the solver's stdin on its own thread, so a solver that stops reading can never block
/// the caller inside `write` (the watchdog in the read path then notices and kills it).
fn spawn_stdin_writer(
    mut stdin: ChildStdin,
    write_error: Arc<Mutex<Option<String>>>,
) -> Sender<Vec<u8>> {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for chunk in rx {
            if let Err(e) = stdin.write_all(&chunk).and_then(|_| stdin.flush()) {
                if let Ok(mut slot) = write_error.lock() {
                    *slot = Some(e.to_string());
                }
                break;
            }
        }
    });
    tx
}

/// One command sent to the solver, kept (bounded) to say which command an `(error ...)` is about.
struct SentCmd {
    first_line: usize,
    n_lines: usize,
    text: String,
}

/// Interactive incremental SMT-LIB2 session over stdin/stdout (ADR-003, ADR-008).
///
/// Robustness contract (never a hang, never unbounded memory, never a silent wrong answer):
/// * every `check-sat` is bounded by `(set-option :timeout <timeout_ms>)`; Z3 then answers
///   `unknown`, which callers map to `Inconclusive`, and the session stays usable;
/// * a host-side watchdog waits at most `timeout_ms` + a grace period for any response; if the
///   solver is silent for longer (hung, or blocked on a full pipe) the process is killed and
///   [`SolverError::Unresponsive`] is returned;
/// * a solver that dies mid-session yields [`SolverError::Crashed`] (exit status + stderr tail);
/// * stdout lines, s-expression responses and stderr are all size-capped, and diagnostics quoted
///   in errors are truncated on UTF-8 boundaries;
/// * `(error ...)` replies are reported with an excerpt of the command that caused them.
///
/// After any error from a read the session is dead (the process is killed) and further calls fail
/// with the original reason.
pub struct Z3Session {
    binary_label: String,
    child: Child,
    writer: Option<Sender<Vec<u8>>>,
    write_error: Arc<Mutex<Option<String>>>,
    out: Receiver<Out>,
    stderr: Arc<Mutex<CappedBuf>>,
    stderr_done: Receiver<std::io::Result<()>>,
    timeout_ms: u64,
    grace_ms: u64,
    sent: VecDeque<SentCmd>,
    sent_bytes: usize,
    lines_sent: usize,
    failure: Option<String>,
}

// Some Linux process launchers return a child that exits 127 even when no
// candidate exists. Report absence only if every lookup is conclusively missing.
// Keep spawn's PATH selection, permissions, and error handling for all other cases.
// The lookup is diagnostic only. It does not establish trust or prevent races.
#[cfg(target_os = "linux")]
fn missing_program(binary: &str) -> bool {
    use std::io::ErrorKind;
    use std::path::Path;
    let absent = |path: &Path| {
        std::fs::metadata(path)
            .is_err_and(|e| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory))
    };
    if binary.contains('/') {
        return absent(Path::new(binary));
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).all(|dir| absent(&dir.join(binary))))
}

impl Z3Session {
    pub fn start(cfg: &SolverConfig) -> Result<Self> {
        cfg.validate()?;
        #[cfg(target_os = "linux")]
        if missing_program(&cfg.binary) {
            return Err(SolverError::SolverUnavailable {
                binary: cfg.binary.clone(),
                detail: std::io::Error::from_raw_os_error(2).to_string(),
            });
        }
        let mut cmd = Command::new(&cfg.binary);
        cmd.args(["-in", "-smt2"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| SolverError::SolverUnavailable {
            binary: cfg.binary.clone(),
            detail: e.to_string(),
        })?;

        let unavailable = |what: &str| SolverError::SolverUnavailable {
            binary: cfg.binary.clone(),
            detail: format!("failed to capture {what}"),
        };
        let stdin = child.stdin.take().ok_or_else(|| unavailable("stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| unavailable("stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| unavailable("stderr"))?;

        let write_error = Arc::new(Mutex::new(None));
        let writer = spawn_stdin_writer(stdin, Arc::clone(&write_error));
        let (done, stderr_done) = mpsc::channel();
        let session = Self {
            binary_label: truncate_utf8(&format!("{:?}", cfg.binary), EXCERPT_BYTES),
            child,
            writer: Some(writer),
            write_error,
            out: spawn_stdout_reader(stdout, MAX_LINE_BYTES),
            stderr: spawn_stderr_drain(stderr, done),
            stderr_done,
            timeout_ms: cfg.timeout_ms,
            grace_ms: (cfg.timeout_ms / 2).max(MIN_WATCHDOG_GRACE_MS),
            sent: VecDeque::new(),
            sent_bytes: 0,
            lines_sent: 0,
            failure: None,
        };
        Ok(session)
    }

    /// Longest the host waits for any single response before declaring the solver hung.
    pub fn watchdog_ms(&self) -> u64 {
        self.timeout_ms.saturating_add(self.grace_ms)
    }

    pub fn send(&mut self, smt: &str) -> Result<()> {
        if smt.trim().is_empty() {
            return Ok(());
        }
        self.ensure_alive()?;
        let mut text = smt.to_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        self.record_sent(&text);
        let write_error = self.write_error.lock().ok().and_then(|g| g.clone());
        if let Some(e) = write_error {
            let err = SolverError::ProtocolError {
                output: format!(
                    "failed writing to solver stdin: {e}{}",
                    self.stderr_suffix()
                ),
            };
            return Err(self.die(err));
        }
        let sent = self
            .writer
            .as_ref()
            .map(|w| w.send(text.into_bytes()).is_ok())
            .unwrap_or(false);
        if !sent {
            let err = SolverError::ProtocolError {
                output: format!("solver stdin is closed{}", self.stderr_suffix()),
            };
            return Err(self.die(err));
        }
        Ok(())
    }

    pub fn push(&mut self) -> Result<()> {
        self.send("(push 1)")
    }

    pub fn pop(&mut self) -> Result<()> {
        self.send("(pop 1)")
    }

    pub fn check_sat(&mut self) -> Result<SatStatus> {
        // Set the per-query timeout right before `(check-sat)` without batching trailing unread
        // commands after `(check-sat)`. `timeout_ms == 0` disables Z3's internal timeout (leaving
        // only the host-side watchdog). On expiry Z3 answers `unknown` and the session stays usable.
        let per_query = if self.timeout_ms == 0 {
            0
        } else {
            self.timeout_ms.min(u64::from(u32::MAX) - 1)
        };
        self.send(&format!("(set-option :timeout {per_query})\n(check-sat)"))?;
        let line = self.read_nonempty_line("check-sat")?;
        match line.trim() {
            "sat" => Ok(SatStatus::Sat),
            "unsat" => Ok(SatStatus::Unsat),
            "unknown" => Ok(SatStatus::Unknown),
            other if other.contains("timeout") => {
                let err = SolverError::Timeout {
                    timeout_ms: self.timeout_ms,
                    context: "the solver printed a bare timeout message".to_string(),
                };
                Err(self.die(err))
            }
            other => {
                let err = SolverError::ProtocolError {
                    output: format!(
                        "expected sat/unsat/unknown after check-sat, got: {}",
                        truncate_utf8(other, EXCERPT_BYTES)
                    ),
                };
                Err(self.die(err))
            }
        }
    }

    pub fn get_unsat_core(&mut self) -> Result<Vec<String>> {
        self.send("(get-unsat-core)")?;
        let sexp = self.read_balanced_sexp("get-unsat-core")?;
        let trimmed = sexp.trim();
        let inner = trimmed
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(trimmed);
        Ok(inner
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect())
    }

    /// Reads `(get-model)` and extracts scalar constant assignments `(name -> value_str)`.
    pub fn get_model_assignments(&mut self) -> Result<BTreeMap<String, String>> {
        self.send("(get-model)")?;
        let sexp = self.read_balanced_sexp("get-model")?;
        Ok(parse_simple_model(&sexp))
    }

    /// Asks only for the values of `symbols` (`(get-value (...))`), in the given order, and
    /// returns them as `name -> value` (`true`/`false`/`5`/`-5`). Every requested symbol must come
    /// back with a scalar value, otherwise the answer is a protocol error (a missing value must
    /// never be silently decoded as a default).
    pub fn get_values(&mut self, symbols: &[String]) -> Result<BTreeMap<String, String>> {
        let mut map = BTreeMap::new();
        for chunk in symbols.chunks(GET_VALUE_CHUNK) {
            self.send(&format!("(get-value ({}))", chunk.join(" ")))?;
            let sexp = self.read_balanced_sexp("get-value")?;
            if let Err(e) = parse_get_value(&sexp, &mut map) {
                return Err(self.die(e));
            }
            if let Some(missing) = chunk.iter().find(|s| !map.contains_key(*s)) {
                let err = SolverError::ProtocolError {
                    output: format!("get-value did not return a value for '{missing}'"),
                };
                return Err(self.die(err));
            }
        }
        Ok(map)
    }

    fn ensure_alive(&self) -> Result<()> {
        match &self.failure {
            Some(reason) => Err(SolverError::ProtocolError {
                output: format!("the solver session already failed and was terminated: {reason}"),
            }),
            None => Ok(()),
        }
    }

    /// Kills the solver and remembers why; returns `err` for convenient `Err(self.die(err))`.
    fn die(&mut self, err: SolverError) -> SolverError {
        if self.failure.is_none() {
            self.failure = Some(err.to_string());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.writer = None;
        err
    }

    fn stderr_suffix(&self) -> String {
        let text = self.stderr.lock().map(|b| b.render()).unwrap_or_default();
        if text.is_empty() {
            String::new()
        } else {
            format!("; solver stderr: {text}")
        }
    }

    fn record_sent(&mut self, text: &str) {
        let n_lines = text.matches('\n').count();
        let kept = if text.len() > SENT_CMD_KEEP_BYTES {
            let mut end = SENT_CMD_KEEP_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text[..end].to_string()
        } else {
            text.to_string()
        };
        self.sent_bytes += kept.len();
        self.sent.push_back(SentCmd {
            first_line: self.lines_sent + 1,
            n_lines,
            text: kept,
        });
        self.lines_sent += n_lines;
        while self.sent_bytes > SENT_LOG_KEEP_BYTES && self.sent.len() > 1 {
            if let Some(old) = self.sent.pop_front() {
                self.sent_bytes -= old.text.len();
            }
        }
    }

    /// Turns a solver `(error "line N column M: ...")` reply into a protocol error that quotes
    /// the command the error refers to.
    fn solver_error(&mut self, reply: &str) -> SolverError {
        let reply = reply.trim();
        let line_no = reply
            .find("line ")
            .map(|i| {
                reply[i + 5..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .and_then(|d| d.parse::<usize>().ok());
        let culprit = match line_no {
            Some(n) => self
                .sent
                .iter()
                .find(|c| n >= c.first_line && n < c.first_line + c.n_lines)
                .map(|c| {
                    c.text
                        .lines()
                        .nth(n - c.first_line)
                        .map(String::from)
                        .unwrap_or_else(|| format!("<truncated prelude line {n}>"))
                })
                .or_else(|| {
                    if self.sent.front().is_some_and(|first| n < first.first_line) {
                        Some(format!("<truncated prelude line {n}>"))
                    } else {
                        self.sent.back().map(|c| c.text.clone())
                    }
                }),
            None => self.sent.back().map(|c| c.text.clone()),
        };
        let command = match culprit {
            Some(c) => format!(
                " (while processing: {})",
                truncate_utf8(c.trim(), EXCERPT_BYTES)
            ),
            None => String::new(),
        };
        let err = if reply.contains("canceled") || reply.contains("timeout") {
            // Z3 reports an expired time limit that hit a command other than `check-sat` as an
            // error; the command may not have taken effect, so the session cannot be trusted.
            SolverError::Timeout {
                timeout_ms: self.timeout_ms,
                context: format!("{}{command}", truncate_utf8(reply, EXCERPT_BYTES)),
            }
        } else {
            SolverError::ProtocolError {
                output: format!(
                    "solver reported an error: {}{command}",
                    truncate_utf8(reply, EXCERPT_BYTES)
                ),
            }
        };
        self.die(err)
    }

    fn recv_line(&mut self, context: &'static str, deadline: Instant) -> Result<String> {
        self.ensure_alive()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        match self.out.recv_timeout(remaining) {
            Ok(Out::Line(l)) => Ok(l),
            Ok(Out::TooLong(prefix)) => {
                let err = SolverError::ProtocolError {
                    output: format!(
                        "solver output line longer than {MAX_LINE_BYTES} bytes during {context}, starting with: {}{}",
                        truncate_utf8(&prefix, EXCERPT_BYTES),
                        self.stderr_suffix()
                    ),
                };
                Err(self.die(err))
            }
            Ok(Out::IoErr(e)) => {
                let err = SolverError::ProtocolError {
                    output: format!(
                        "failed reading solver stdout during {context}: {e}{}",
                        self.stderr_suffix()
                    ),
                };
                Err(self.die(err))
            }
            Ok(Out::Eof) | Err(RecvTimeoutError::Disconnected) => {
                let status = self.exit_detail();
                let write = self.write_error.lock().ok().and_then(|g| g.clone());
                let detail = format!(
                    "{status}; configured solver: {}{}{}",
                    self.binary_label,
                    write
                        .map(|w| format!("; stdin write failed: {w}"))
                        .unwrap_or_default(),
                    self.stderr_suffix()
                );
                Err(self.die(SolverError::Crashed {
                    context: context.to_string(),
                    detail,
                }))
            }
            Err(RecvTimeoutError::Timeout) => {
                let err = SolverError::Unresponsive {
                    context: context.to_string(),
                    waited_ms: self.watchdog_ms(),
                    timeout_ms: self.timeout_ms,
                    stderr: self.stderr_suffix(),
                };
                Err(self.die(err))
            }
        }
    }

    /// Describes how a solver that closed its stdout ended (waiting briefly for it to exit).
    fn exit_detail(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                // Reaping the child does not synchronize with the stderr reader. Share the
                // exit budget: a descendant may keep the pipe open indefinitely.
                let remaining = deadline.saturating_duration_since(Instant::now());
                let mut detail = format!("the solver exited ({status})");
                match self.stderr_done.recv_timeout(remaining) {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => detail.push_str(&format!("; stderr read failed: {e}")),
                    Err(RecvTimeoutError::Timeout) => detail.push_str("; stderr drain timed out"),
                    Err(RecvTimeoutError::Disconnected) => {
                        detail.push_str("; stderr reader stopped")
                    }
                }
                return detail;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return "the solver closed its output but did not exit".to_string();
            }
            thread::sleep(remaining.min(Duration::from_millis(20)));
        }
    }

    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.watchdog_ms())
    }

    fn read_nonempty_line(&mut self, context: &'static str) -> Result<String> {
        let deadline = self.deadline();
        loop {
            let line = self.recv_line(context, deadline)?;
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            if t.starts_with("(error") {
                return Err(self.solver_error(t));
            }
            return Ok(t.to_string());
        }
    }

    fn read_balanced_sexp(&mut self, context: &'static str) -> Result<String> {
        let deadline = self.deadline();
        let mut buf = String::new();
        let mut depth: i64 = 0;
        let mut started = false;
        let mut quote: Option<char> = None;

        loop {
            let line = self.recv_line(context, deadline)?;
            if !started {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                if t.starts_with("(error") {
                    return Err(self.solver_error(t));
                }
                if !t.starts_with('(') {
                    let err = SolverError::ProtocolError {
                        output: format!(
                            "expected an s-expression after {context}, got: {}",
                            truncate_utf8(t, EXCERPT_BYTES)
                        ),
                    };
                    return Err(self.die(err));
                }
            }
            for ch in line.chars() {
                match quote {
                    Some(q) => {
                        if ch == q {
                            quote = None;
                        }
                    }
                    None => match ch {
                        '"' | '|' => quote = Some(ch),
                        '(' => {
                            depth += 1;
                            started = true;
                        }
                        ')' => depth -= 1,
                        _ => {}
                    },
                }
            }
            buf.push_str(&line);
            buf.push('\n');
            if buf.len() > MAX_RESPONSE_BYTES {
                let err = SolverError::ProtocolError {
                    output: format!(
                        "solver response to {context} exceeds {MAX_RESPONSE_BYTES} bytes; starts with: {}",
                        truncate_utf8(&buf, EXCERPT_BYTES)
                    ),
                };
                return Err(self.die(err));
            }
            if started && depth <= 0 {
                return Ok(buf);
            }
        }
    }
}

/// Smallest grace period added to the per-query timeout before the watchdog fires.
pub const MIN_WATCHDOG_GRACE_MS: u64 = 2000;

impl Drop for Z3Session {
    fn drop(&mut self) {
        self.writer = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Parses the answer of `(get-value (s1 s2 ...))`, i.e. `((s1 v1) (s2 v2) ...)`, into `out`.
fn parse_get_value(sexp: &str, out: &mut BTreeMap<String, String>) -> Result<()> {
    let tokens = tokenize_sexp(sexp);
    let bad = |what: &str| SolverError::ProtocolError {
        output: format!(
            "malformed get-value response ({what}): {}",
            truncate_utf8(sexp.trim(), EXCERPT_BYTES)
        ),
    };
    let mut i = 0;
    let expect = |i: &mut usize, t: &str| -> bool {
        if tokens.get(*i).map(String::as_str) == Some(t) {
            *i += 1;
            true
        } else {
            false
        }
    };
    if !expect(&mut i, "(") {
        return Err(bad("missing opening parenthesis"));
    }
    while tokens.get(i).map(String::as_str) == Some("(") {
        i += 1;
        let name = tokens.get(i).ok_or_else(|| bad("truncated pair"))?.clone();
        i += 1;
        let value = if expect(&mut i, "(") {
            // `(- 5)`
            if !expect(&mut i, "-") {
                return Err(bad("unsupported compound value"));
            }
            let n = tokens.get(i).ok_or_else(|| bad("truncated negative"))?;
            i += 1;
            if !expect(&mut i, ")") {
                return Err(bad("unsupported compound value"));
            }
            format!("-{n}")
        } else {
            let v = tokens.get(i).ok_or_else(|| bad("missing value"))?.clone();
            i += 1;
            v
        };
        if !expect(&mut i, ")") {
            return Err(bad("pair not closed"));
        }
        out.insert(name, value);
    }
    if !expect(&mut i, ")") {
        return Err(bad("missing closing parenthesis"));
    }
    Ok(())
}

/// Parses Z3's `(define-fun <name> () <Sort> <value>)` entries from `(get-model)`.
fn parse_simple_model(sexp: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let tokens = tokenize_sexp(sexp);
    let mut i = 0;
    while i + 5 < tokens.len() {
        if tokens[i] == "(" && tokens[i + 1] == "define-fun" {
            let name = tokens[i + 2].clone();
            // Skip `()` and `<Sort>`
            let mut j = i + 3;
            if j < tokens.len() && tokens[j] == "(" {
                j += 1;
                while j < tokens.len() && tokens[j] != ")" {
                    j += 1;
                }
                j += 1; // skip ')'
            }
            if j < tokens.len() {
                j += 1; // skip Sort (Bool or Int)
            }
            // Value may be `true`, `false`, `5`, or `(- 5)`
            if j < tokens.len() {
                if tokens[j] == "(" && j + 3 < tokens.len() && tokens[j + 1] == "-" {
                    map.insert(name, format!("-{}", tokens[j + 2]));
                    i = j + 4;
                    continue;
                } else {
                    map.insert(name, tokens[j].clone());
                    i = j + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    map
}

fn tokenize_sexp(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in src.chars() {
        if ch == '(' || ch == ')' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            out.push(ch.to_string());
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_utf8_never_splits_a_character_and_marks_the_cut() {
        assert_eq!(truncate_utf8("short", 10), "short");
        // Each 'é' is two bytes: a cut at an odd offset must back off to a boundary.
        let s = "é".repeat(50);
        for max in 0..s.len() {
            let t = truncate_utf8(&s, max);
            assert!(t.contains("[truncated"), "max={max}: {t}");
            assert!(t.is_char_boundary(t.len()));
            let kept = t.split("...[truncated").next().unwrap();
            assert!(kept.len() <= max && kept.chars().all(|c| c == 'é'));
        }
    }

    #[test]
    fn capped_buf_keeps_a_valid_utf8_prefix_and_counts_the_rest() {
        let mut b = CappedBuf::default();
        let chunk = "é".repeat(1000).into_bytes();
        for _ in 0..10 {
            b.push(&chunk);
        }
        let text = b.render();
        assert!(
            text.len() < STDERR_CAP_BYTES + 64,
            "bounded: {}",
            text.len()
        );
        assert!(text.contains("...[truncated"), "{text}");
        assert!(
            !text.contains('\u{FFFD}'),
            "no replacement char from a cut: {text}"
        );
        assert_eq!(b.dropped, 10 * chunk.len() - STDERR_CAP_BYTES);
    }

    #[test]
    fn capped_line_reader_rejects_oversize_lines_without_reading_them_all() {
        let data = vec![b'x'; 10_000];
        let mut r = std::io::BufReader::with_capacity(64, &data[..]);
        match read_capped_line(&mut r, 100).unwrap() {
            Out::TooLong(prefix) => assert!(prefix.len() <= 100),
            _ => panic!("expected TooLong"),
        }
        let mut r = std::io::BufReader::new(&b"sat\nunsat\n\nlast"[..]);
        let mut lines = Vec::new();
        loop {
            match read_capped_line(&mut r, 100).unwrap() {
                Out::Line(l) => lines.push(l),
                Out::Eof => break,
                _ => panic!("unexpected"),
            }
        }
        assert_eq!(lines, ["sat", "unsat", "", "last"]);
    }

    #[test]
    fn get_value_responses_are_parsed_including_negative_numbers() {
        let mut m = BTreeMap::new();
        parse_get_value(
            "((in_A_0 true)\n (attr_A_x_0 (- 5))\n (attr_A_y_0 12))\n",
            &mut m,
        )
        .unwrap();
        assert_eq!(m["in_A_0"], "true");
        assert_eq!(m["attr_A_x_0"], "-5");
        assert_eq!(m["attr_A_y_0"], "12");
        let mut m = BTreeMap::new();
        parse_get_value("()", &mut m).unwrap();
        assert!(m.is_empty());
        for bad in ["(", "((a))", "((a (b c)))", "((a 1)", "garbage"] {
            assert!(
                parse_get_value(bad, &mut BTreeMap::new()).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }
}
