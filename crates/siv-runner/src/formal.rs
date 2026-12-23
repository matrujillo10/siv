use crate::wasm::{STDERR_EXCERPT_LIMIT, error_verdict, parse_backend_findings};
use siv_ir::backend::BackendInput;
use siv_ir::manifest::{BackendExecution, BackendManifest};
use siv_ir::verdict::{BackendVerdict, ErrorKind, L2Tier, VerdictStatus};
use siv_process::{SubprocessSpec, run_subprocess, truncate_excerpt};
use std::path::Path;
use std::time::{Duration, Instant};

/// Cap on the JSONL a formal back-end may write to stdout (64 MiB). A back-end that exceeds it
/// is killed and reported as `ERROR` (`invalid_output`), never parsed from a truncated stream.
pub(crate) const FORMAL_MAX_STDOUT_BYTES: usize = 64 * 1024 * 1024;

/// Executes a `formal` / model-checking Back-end (Lean, Quint, Apalache, Z3 wrapper)
/// as a controlled subprocess using the exact same JSON-in / JSONL-out contract + `trace`
/// (ADR-005 & ADR-010), through the unified subprocess runner (`siv-process`): concurrent pipe
/// draining, process-group kill on timeout, scrubbed environment, address-space limit and bounded
/// output. Every abnormal ending (timeout, signal, non-zero exit, output flood, malformed output)
/// is an `ERROR` verdict, never `PASS`.
pub fn run_formal_backend(
    backend_dir: &Path,
    manifest: &BackendManifest,
    input: &BackendInput,
    l2_tier: L2Tier,
) -> BackendVerdict {
    let start = Instant::now();
    let timeout_ms = manifest.timeout_ms.max(50);

    let BackendExecution::Formal { command } = &manifest.execution else {
        return error_verdict(
            manifest,
            l2_tier,
            ErrorKind::Crash,
            0,
            "run_formal_backend called on non-formal Back-end".to_string(),
        );
    };

    if command.is_empty() {
        return error_verdict(
            manifest,
            l2_tier,
            ErrorKind::Crash,
            0,
            "formal backend.toml missing `command` array".to_string(),
        );
    }

    let args: Vec<std::ffi::OsString> = command[1..]
        .iter()
        .map(|arg| {
            let candidate = backend_dir.join(arg);
            if candidate.is_file() {
                candidate.into_os_string()
            } else {
                arg.into()
            }
        })
        .collect();
    let stdin_bytes = match serde_json::to_vec(input) {
        Ok(b) => b,
        Err(e) => {
            return error_verdict(
                manifest,
                l2_tier,
                ErrorKind::Crash,
                0,
                format!("failed serializing BackendInput for formal backend: {e}"),
            );
        }
    };
    let spec = SubprocessSpec::new(&command[0], args)
        .stdin(stdin_bytes)
        .timeout(Duration::from_millis(timeout_ms))
        .max_stdout_bytes(FORMAL_MAX_STDOUT_BYTES);

    let output = match run_subprocess(&spec) {
        Ok(o) => o,
        Err(e) => {
            return error_verdict(
                manifest,
                l2_tier,
                ErrorKind::Crash,
                start.elapsed().as_millis() as u64,
                format!("failed running formal backend '{}': {e}", command[0]),
            );
        }
    };
    let elapsed_ms = start.elapsed().as_millis() as u64;

    if output.timed_out {
        let mut msg =
            format!("formal backend timed out after {timeout_ms}ms (process group killed)");
        let stderr = truncate_excerpt(&output.stderr, STDERR_EXCERPT_LIMIT);
        if !stderr.is_empty() {
            msg.push_str(&format!("; stderr: {stderr}"));
        }
        return error_verdict(manifest, l2_tier, ErrorKind::Timeout, elapsed_ms, msg);
    }
    if output.output_limit_exceeded {
        return error_verdict(
            manifest,
            l2_tier,
            ErrorKind::InvalidOutput,
            elapsed_ms,
            format!(
                "formal backend wrote more than {FORMAL_MAX_STDOUT_BYTES} bytes to stdout \
                 (output limit exceeded; process group killed)"
            ),
        );
    }
    if !output.success() {
        return error_verdict(
            manifest,
            l2_tier,
            ErrorKind::Crash,
            elapsed_ms,
            format!(
                "formal backend {}: {}",
                output.failure_summary(),
                truncate_excerpt(&output.stderr, STDERR_EXCERPT_LIMIT)
            ),
        );
    }

    let stdout = output.stdout_lossy();
    let mut bv = parse_backend_findings(manifest, l2_tier, &stdout, elapsed_ms);
    if bv.status != VerdictStatus::Error {
        bv.entities_evaluated = Some(input.entities.len());
    }
    bv
}
