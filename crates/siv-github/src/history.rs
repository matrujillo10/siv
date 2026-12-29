use crate::api::{
    Api, MAX_ARTIFACT_BYTES, check, check_part, http_status, parse_timestamp, valid_sha,
};
use crate::repository_path;
use serde::Deserialize;
use siv_governance::authorization::{
    AuthorizationContext, HistoricalEvaluation, ProviderError, ProviderResult,
};
use siv_governance::report::EvaluationReport;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const DEFAULT_WORKFLOW: &str = ".github/workflows/siv-governance-evaluate.yml";
const ARTIFACT_NAME: &str = "governance-report";
static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

#[derive(Deserialize)]
struct RunPage {
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    head_sha: String,
    path: String,
    event: String,
    created_at: String,
    run_attempt: u32,
    pull_requests: Vec<RunPull>,
    html_url: String,
}

#[derive(Deserialize)]
struct JobPage {
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    name: String,
    completed_at: Option<String>,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct RunPull {
    number: u64,
}

#[derive(Deserialize)]
struct ArtifactPage {
    artifacts: Vec<Artifact>,
}

#[derive(Deserialize)]
struct Artifact {
    name: String,
    expired: bool,
    created_at: String,
    size_in_bytes: u64,
}

#[derive(Deserialize)]
struct WorkflowFile {
    sha: String,
    #[serde(rename = "type")]
    kind: String,
}

pub(crate) fn evaluations(
    api: &Api,
    context: &AuthorizationContext,
    head_sha: &str,
    before: u64,
) -> ProviderResult<Vec<HistoricalEvaluation>> {
    if !valid_sha(head_sha) {
        return Err(ProviderError::Technical(
            "invalid GitHub review head SHA".into(),
        ));
    }
    let workflow = std::env::var("SIV_GOVERNANCE_EVALUATION_WORKFLOW")
        .unwrap_or_else(|_| DEFAULT_WORKFLOW.into());
    let filename = workflow.strip_prefix(".github/workflows/").ok_or_else(|| {
        ProviderError::Technical(
            "SIV_GOVERNANCE_EVALUATION_WORKFLOW must be a path under .github/workflows".into(),
        )
    })?;
    check_part(filename)?;
    let base_path = repository_path(context)?;
    if let Ok(expected_blob) = std::env::var("SIV_GOVERNANCE_EVALUATION_BLOB") {
        if !valid_sha(&expected_blob) {
            return Err(ProviderError::Technical(
                "SIV_GOVERNANCE_EVALUATION_BLOB must be a Git blob SHA".into(),
            ));
        }
        let historical: Option<WorkflowFile> =
            api.rest_optional(&format!("{base_path}/contents/{workflow}?ref={head_sha}"))?;
        if !historical.is_some_and(|file| file.kind == "file" && file.sha == expected_blob) {
            // A review on an older head cannot authorize the current report
            // using a producer the protected workflow no longer recognizes.
            return Ok(Vec::new());
        }
    }
    let endpoint = format!(
        "{base_path}/actions/workflows/{filename}/runs?head_sha={head_sha}&event=pull_request&per_page=100"
    );
    let runs = match api.rest_pages::<RunPage>(&endpoint) {
        Ok(runs) => runs,
        Err(ProviderError::Inconclusive(_)) if workflow_missing(api, &base_path, filename)? => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };

    let mut candidates = Vec::new();
    for run in runs.into_iter().flat_map(|page| page.workflow_runs) {
        if run.event != "pull_request"
            || run.head_sha != head_sha
            || run.path.split('@').next() != Some(workflow.as_str())
            || parse_timestamp(&run.created_at)? >= before
        {
            continue;
        }
        let linked = run.pull_requests.iter().any(|pr| pr.number == context.pr);
        if !linked && !run.pull_requests.is_empty() {
            continue;
        }
        if let Some((attempt, completed_at, succeeded)) =
            latest_attempt_before(api, &base_path, &run, before)?
        {
            candidates.push((completed_at, run, attempt, succeeded, linked));
        }
    }
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));

    let mut records = Vec::new();
    for (completed_at, run, attempt, succeeded, linked) in candidates {
        if records
            .first()
            .is_some_and(|record: &HistoricalEvaluation| completed_at < record.completed_at)
        {
            break;
        }

        let mut report = if succeeded {
            report_for_run(api, context, &base_path, run.id, attempt, completed_at)?
        } else {
            None
        };
        if report
            .as_ref()
            .is_some_and(|report| report.context.pr != Some(context.pr))
        {
            if !linked {
                // A fork run may have no PR list. Ignore a report for another PR.
                continue;
            }
            report = None;
        }
        // A missing report for a recent run on this head is ambiguous for forks.
        // Retain the timestamp so an implicit vote cannot fall back to an older report.
        records.push(HistoricalEvaluation {
            completed_at,
            head_sha: run.head_sha,
            report,
            reference: run.html_url,
        });
    }
    Ok(records)
}

fn latest_attempt_before(
    api: &Api,
    base_path: &str,
    run: &Run,
    before: u64,
) -> ProviderResult<Option<(u32, u64, bool)>> {
    // A rerun may finish after the review. Use the job's completion time for
    // each attempt so reruns and later edits to the run metadata do not move it.
    for attempt in (1..=run.run_attempt).rev() {
        let pages = api.rest_pages::<JobPage>(&format!(
            "{base_path}/actions/runs/{}/attempts/{attempt}/jobs?per_page=100",
            run.id
        ))?;
        for job in pages.into_iter().flat_map(|page| page.jobs) {
            if job.name == "evaluate"
                && let Some(timestamp) = job.completed_at
            {
                let completed_at = parse_timestamp(&timestamp)?;
                if completed_at < before {
                    return Ok(Some((
                        attempt,
                        completed_at,
                        job.conclusion.as_deref() == Some("success"),
                    )));
                }
            }
        }
    }
    Ok(None)
}

fn workflow_missing(api: &Api, base_path: &str, name: &str) -> ProviderResult<bool> {
    #[derive(Deserialize)]
    struct Workflow {
        id: u64,
    }

    if let Some(workflow) =
        api.rest_optional::<Workflow>(&format!("{base_path}/actions/workflows/{name}"))?
    {
        if workflow.id == 0 {
            return Err(ProviderError::Technical(
                "GitHub returned an invalid workflow ID".into(),
            ));
        }
        return Ok(false);
    }
    // A successful repository workflows lookup distinguishes an absent configured workflow from
    // a token that cannot read Actions resources.
    let _: serde_json::Value = api.rest(&format!("{base_path}/actions/workflows?per_page=1"))?;
    Ok(true)
}

fn report_for_run(
    api: &Api,
    context: &AuthorizationContext,
    base_path: &str,
    run_id: u64,
    attempt: u32,
    completed_at: u64,
) -> ProviderResult<Option<EvaluationReport>> {
    let artifacts = api.rest_pages::<ArtifactPage>(&format!(
        "{base_path}/actions/runs/{run_id}/artifacts?per_page=100"
    ))?;
    let artifact_name = format!("{ARTIFACT_NAME}-{attempt}");
    let mut matching = artifacts
        .into_iter()
        .flat_map(|page| page.artifacts)
        .filter(|artifact| artifact.name == artifact_name);
    let Some(artifact) = matching.next() else {
        return Ok(None);
    };
    if matching.next().is_some() {
        return Ok(None);
    }
    if artifact.expired || parse_timestamp(&artifact.created_at)? > completed_at {
        return Ok(None);
    }
    if artifact.size_in_bytes > MAX_ARTIFACT_BYTES {
        return Err(ProviderError::Technical(
            "GitHub historical governance artifact exceeds the size limit".into(),
        ));
    }
    download_report(api, context, run_id, &artifact_name)
}

fn download_report(
    api: &Api,
    context: &AuthorizationContext,
    run_id: u64,
    artifact_name: &str,
) -> ProviderResult<Option<EvaluationReport>> {
    let directory = ArtifactDirectory::create()?;
    let args = [
        "run",
        "download",
        &run_id.to_string(),
        "--repo",
        &context.repository,
        "--name",
        artifact_name,
        "--dir",
        directory.0.to_str().ok_or_else(|| {
            ProviderError::Technical("GitHub artifact temporary path is not UTF-8".into())
        })?,
    ];
    let label = "historical governance artifact";
    let result = api.run(args, label)?;
    if !result.success()
        && (matches!(http_status(&result.stderr), Some(404 | 410))
            || result.stderr.contains("no artifacts found to download"))
    {
        return Ok(None);
    }
    check(&result, label)?;
    let path = directory.0.join("governance-report.json");
    let metadata = fs::symlink_metadata(&path).map_err(|error| missing_report(error, label))?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_ARTIFACT_BYTES {
        return Err(ProviderError::Technical(format!(
            "invalid report file in {label}"
        )));
    }
    let data = fs::read(&path).map_err(|error| missing_report(error, label))?;
    serde_json::from_slice(&data)
        .map(Some)
        .map_err(|error| ProviderError::Technical(format!("invalid JSON in {label}: {error}")))
}

fn missing_report(error: std::io::Error, label: &str) -> ProviderError {
    ProviderError::Technical(format!("could not read report from {label}: {error}"))
}

struct ArtifactDirectory(PathBuf);

impl ArtifactDirectory {
    fn create() -> ProviderResult<Self> {
        let base = std::env::temp_dir();
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        loop {
            let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let directory = base.join(format!("siv-gh-{}-{id}", std::process::id()));
            match builder.create(&directory) {
                Ok(()) => return Ok(Self(directory)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(ProviderError::Technical(format!(
                        "could not create artifact directory: {error}"
                    )));
                }
            }
        }
    }
}

impl Drop for ArtifactDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
