//! Author opt-in for opaque rules. A cache hit still requires the current
//! backend package, command, trust configuration and certification evidence.
use super::{Reuse, digest};
use crate::certification::{
    CertificationEvidence, CertificationInputs, RuleSubject, resolve_artifact,
};
use crate::formal::{FormalEnvironment, formal_spec};
use siv_ir::backend::BACKEND_SCHEMA_VERSION;
use siv_ir::manifest::{BackendExecution, BackendManifest};
use siv_ir::verdict::{BackendVerdict, L2Tier, VerdictStatus};
use siv_lang::TypeEnv;
use siv_pkg::{LoadedBackend, LoadedProject};
use siv_process::resolve_program;
use siv_store::{dependency_fingerprint, hash_file_streaming};
use std::path::Path;

fn file(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    digest(&(
        path,
        path.canonicalize().ok()?,
        hash_file_streaming(path).ok()?,
    ))
}

fn execution(backend: &LoadedBackend, verifier: &FormalEnvironment<'_>) -> Option<String> {
    let dir = &backend.dir;
    match &backend.manifest.execution {
        BackendExecution::Declarative => None,
        BackendExecution::Programmatic { entry } => {
            let path = dir.join(entry);
            if Path::new(entry).is_absolute()
                || !path
                    .canonicalize()
                    .ok()?
                    .starts_with(dir.canonicalize().ok()?)
            {
                return None;
            }
            file(&path)
        }
        BackendExecution::Formal { command } => {
            let (program, args) = command.split_first()?;
            let spec = formal_spec(
                dir,
                program,
                args,
                backend.manifest.timeout_ms,
                Some(verifier),
            )
            .ok()?;
            let executable = file(&resolve_program(&spec).ok()?)?;
            let cwd = spec.cwd.clone().or_else(|| std::env::current_dir().ok())?;
            let mut files = Vec::new();
            for arg in &spec.args {
                let path = cwd.join(arg);
                if path.try_exists().ok()? {
                    files.push(file(&path)?);
                }
            }
            // Hash the same child environment as run_subprocess. Never store
            // environment values or include them in diagnostics.
            let mut env = spec.child_environment();
            env.sort();
            digest(&(
                executable,
                cwd,
                spec.args,
                files,
                env,
                spec.address_space_limit.resolve(),
                spec.timeout,
                spec.max_stdout_bytes,
                spec.max_stderr_bytes,
            ))
        }
    }
}

#[derive(PartialEq)]
pub(crate) struct OpaqueKey {
    digest: String,
    tier: L2Tier,
}

impl OpaqueKey {
    fn matches(&self, manifest: &BackendManifest, raw: &BackendVerdict) -> bool {
        raw.backend_id == manifest.id
            && raw.rule == manifest.rule
            && raw.regime == manifest.regime
            && raw.l2_tier == self.tier
            && raw.blind_spots == manifest.blind_spots
            && raw.has_conclusive_findings()
            && raw.error.is_none()
            && !raw.blocking_no_evidence
            && (raw.status == VerdictStatus::Pass) == raw.findings.is_empty()
            && raw
                .findings
                .iter()
                .all(|f| f.rule == manifest.rule && f.fingerprint.is_empty())
    }
}

impl Reuse {
    pub fn opaque_key(
        &self,
        project: &LoadedProject,
        backend: &LoadedBackend,
        evidence: &CertificationEvidence,
        subject: RuleSubject<'_>,
        env: &TypeEnv,
    ) -> Option<OpaqueKey> {
        let manifest = &backend.manifest;
        if !manifest.cacheable || manifest.rule != subject.name() {
            return None;
        }
        let verifier = FormalEnvironment::project(&project.root);
        let execution = execution(backend, &verifier)?;
        let inputs = CertificationInputs::compute_in(
            evidence,
            &backend.dir,
            manifest,
            subject,
            env,
            Some(&verifier),
        )
        .ok()?;
        let certification = inputs.key();
        let resolution = resolve_artifact(&project.root, manifest, inputs);
        if resolution.warning.is_some() {
            return None;
        }
        // BackendInput is a sorted projection of these facts, schema, bindings,
        // metamodels and resolved parameters (currently empty for opaque rules).
        // Include files the narrower certification fingerprint may ignore.
        let digest = digest(&(
            &self.record.projection_key,
            BACKEND_SCHEMA_VERSION,
            &project.runtime.backends,
            manifest,
            certification,
            resolution.tier,
            dependency_fingerprint(&backend.dir, &[".".to_string()]).ok()?,
            execution,
        ))?;
        Some(OpaqueKey {
            digest,
            tier: resolution.tier,
        })
    }

    pub fn get_opaque(
        &mut self,
        key: &OpaqueKey,
        manifest: &BackendManifest,
    ) -> Option<BackendVerdict> {
        self.record.projection.as_ref()?;
        let raw = self.record.opaque.get(&key.digest)?;
        if !key.matches(manifest, raw) {
            return None;
        }
        self.active_opaque.insert(key.digest.clone());
        Some(raw.clone())
    }

    pub fn observe_opaque(
        &mut self,
        key: &OpaqueKey,
        manifest: &BackendManifest,
        raw: &BackendVerdict,
    ) {
        if self.record.projection.is_some() && key.matches(manifest, raw) {
            self.active_opaque.insert(key.digest.clone());
            self.record.opaque.insert(key.digest.clone(), raw.clone());
            self.changed = true;
        }
    }
}
