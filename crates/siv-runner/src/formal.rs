use crate::wasm::{STDERR_EXCERPT_LIMIT, error_verdict, parse_backend_findings};
use siv_ir::backend::BackendInput;
use siv_ir::manifest::{BackendExecution, BackendManifest};
use siv_ir::verdict::{BackendVerdict, ErrorKind, L2Tier, VerdictStatus};
use siv_process::{
    EnvPolicy, SubprocessError, SubprocessSpec, resolve_program, run_subprocess, truncate_excerpt,
};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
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
    run_formal_backend_in(backend_dir, manifest, input, l2_tier, None)
}

/// Execution paths and environment for a formal backend using separate verifier and system roots.
#[derive(Clone, Copy)]
pub struct FormalEnvironment<'a> {
    pub verification_root: &'a Path,
    pub system_root: &'a Path,
    /// Present only for a run with isolated subprocess storage.
    pub scratch: Option<&'a Path>,
    pub path: Option<&'a OsStr>,
}

impl<'a> FormalEnvironment<'a> {
    /// Use the same working directory and file resolution in local test,
    /// certification and execution, even when the caller is outside the project.
    pub fn project(root: &'a Path) -> Self {
        Self {
            verification_root: root,
            system_root: root,
            scratch: None,
            path: None,
        }
    }

    fn policy(&self) -> EnvPolicy {
        let mut policy = EnvPolicy::default();
        if let Some(tmp) = self.scratch {
            policy = policy
                .set("SIV_PROJECT_ROOT", self.system_root)
                .set("SIV_SYSTEM_ROOT", self.system_root)
                .set("SIV_VERIFICATION_ROOT", self.verification_root)
                .set("TMPDIR", tmp)
                .set("TEMP", tmp)
                .set("TMP", tmp);
        }
        if let Some(path) = self.path {
            policy = policy.set("PATH", path);
        }
        policy
    }

    pub fn verifier_file(&self, package: &Path, name: &str) -> Option<PathBuf> {
        [package, self.verification_root]
            .into_iter()
            .map(|root| root.join(name))
            .find(|candidate| candidate.is_file())
            .and_then(|file| file.canonicalize().ok())
    }

    pub fn resolve_verifier_program(
        &self,
        package: &Path,
        program: &str,
    ) -> Result<PathBuf, SubprocessError> {
        // Bare executables come from the child's PATH, even when a
        // same-named file happens to exist next to the manifest.
        if Path::new(program).components().count() == 1 {
            return self.resolve_with_policy(program.into());
        }
        let candidate = self
            .verifier_file(package, program)
            .map_or_else(|| OsString::from(program), PathBuf::into_os_string);
        self.resolve_with_policy(candidate)
    }

    pub(crate) fn resolve_with_policy(
        &self,
        candidate: OsString,
    ) -> Result<PathBuf, SubprocessError> {
        let spec = SubprocessSpec::new(candidate, std::iter::empty::<&str>())
            .cwd(self.verification_root)
            .env(self.policy());
        resolve_program(&spec)
    }
}

/// The cache fingerprint and actual launch must see the same subprocess,
/// excluding stdin (the projection is keyed separately).
pub(crate) fn formal_spec(
    backend_dir: &Path,
    program: &str,
    args: &[String],
    timeout_ms: u64,
    environment: Option<&FormalEnvironment<'_>>,
) -> Result<SubprocessSpec, SubprocessError> {
    let standalone = FormalEnvironment::project(backend_dir);
    let env = environment.unwrap_or(&standalone);
    let program = env.resolve_verifier_program(backend_dir, program)?;
    let args = args.iter().map(|arg| {
        env.verifier_file(backend_dir, arg)
            .map_or_else(|| OsString::from(arg), PathBuf::into_os_string)
    });
    Ok(SubprocessSpec::new(program, args)
        .cwd(env.verification_root)
        .env(env.policy())
        .timeout(Duration::from_millis(timeout_ms.max(50)))
        .max_stdout_bytes(FORMAL_MAX_STDOUT_BYTES))
}

/// Like [`run_formal_backend`], with an optional verifier-local execution context.
pub fn run_formal_backend_in(
    backend_dir: &Path,
    manifest: &BackendManifest,
    input: &BackendInput,
    l2_tier: L2Tier,
    environment: Option<FormalEnvironment<'_>>,
) -> BackendVerdict {
    let start = Instant::now();

    let BackendExecution::Formal { command } = &manifest.execution else {
        return error_verdict(
            manifest,
            l2_tier,
            ErrorKind::Crash,
            0,
            "run_formal_backend called on non-formal Back-end".to_string(),
        );
    };

    let Some((program, args)) = command.split_first() else {
        return error_verdict(
            manifest,
            l2_tier,
            ErrorKind::Crash,
            0,
            "formal backend.toml missing `command` array".to_string(),
        );
    };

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
    let spec = match formal_spec(
        backend_dir,
        program,
        args,
        manifest.timeout_ms,
        environment.as_ref(),
    ) {
        Ok(spec) => spec.stdin(stdin_bytes),
        Err(e) => {
            return error_verdict(
                manifest,
                l2_tier,
                ErrorKind::Crash,
                start.elapsed().as_millis() as u64,
                format!("could not resolve formal backend '{program}': {e}"),
            );
        }
    };
    let timeout_ms = spec.timeout.as_millis() as u64;
    let output = match run_subprocess(&spec) {
        Ok(o) => o,
        Err(e) => {
            return error_verdict(
                manifest,
                l2_tier,
                ErrorKind::Crash,
                start.elapsed().as_millis() as u64,
                format!("failed running formal backend '{program}': {e}"),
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
        bv.coverage_kind = siv_ir::verdict::CoverageKind::Entities;
    }
    bv
}
