#![cfg(unix)]

use serde_json::json;
use siv_github::GitHubProvider;
use siv_governance::authorization::{AuthorizationContext, Mode, Status, authorize};
use siv_governance::policy::{ApprovalMode, Decision, EffectivePolicy};
use siv_governance::report::{EvaluationReport, ExitCode, RevisionContext};
use siv_governance::requests::{Request, Scope};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

const MOCK_GH: &str = r#"#!/bin/sh
set -eu
case "$*" in
  "api --hostname github.com repos/acme/app/pulls/7")
    cat <<'JSON'
{"number":7,"base":{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","repo":{"full_name":"acme/app"}},"head":{"sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},"merge_commit_sha":"cccccccccccccccccccccccccccccccccccccccc","user":{"id":7,"login":"author"}}
JSON
    ;;
  *'comments(first:100'*)
    cat <<'JSON'
[{"data":{"repository":{"pullRequest":{"comments":{"nodes":[{"author":{"__typename":"User","databaseId":41,"login":"writer"},"editor":{"__typename":"User","databaseId":10,"login":"moderator"},"body":"/siv revoke all","createdAt":"2025-01-01T00:00:01Z","lastEditedAt":"2025-01-01T00:00:03Z","url":"https://github.com/acme/app/pull/7#issuecomment-8"}],"pageInfo":{"hasNextPage":false,"endCursor":"c"}}}}}}]
JSON
    ;;
  *'reviewDecision baseRefOid headRefOid'*)
    cat <<'JSON'
{"data":{"repository":{"pullRequest":{"reviewDecision":"APPROVED","baseRefOid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","headRefOid":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}}}
JSON
    ;;
  *'/pulls/7/reviews?per_page=100')
    cat <<'JSON'
[[{"user":{"id":41,"login":"writer"},"state":"APPROVED","submitted_at":"2025-01-01T00:00:04Z","commit_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","html_url":"https://github.com/acme/app/pull/7#pullrequestreview-9"}]]
JSON
    ;;
  *'/collaborators/writer/permission')
    if [ "$SIV_TEST_GOVERNANCE_CASE" = restricted ]; then
      echo 'gh: Resource not accessible by integration (HTTP 403)' >&2
      exit 1
    fi
    cat <<'JSON'
{"user":{"id":41,"login":"writer"},"permission":"write"}
JSON
    ;;
  *'/contents/.github/workflows/siv-governance-evaluate.yml?ref='*)
    sha=dddddddddddddddddddddddddddddddddddddddd
    if [ "$SIV_TEST_GOVERNANCE_CASE" = changed_workflow ]; then
      sha=eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee
    fi
    printf '{"type":"file","sha":"%s"}\n' "$sha"
    ;;
  *'/siv-governance-evaluate.yml/runs?head_sha='*)
    printf '%s' '[{"workflow_runs":[{"id":12,"head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","path":".github/workflows/siv-governance-evaluate.yml","event":"pull_request","created_at":"2025-01-01T00:00:01Z","run_attempt":2,"pull_requests":[{"number":7}],"html_url":"https://github.com/acme/app/actions/runs/12"}'
    if [ "$SIV_TEST_GOVERNANCE_CASE" = failed ]; then
      printf '%s' ',{"id":13,"head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","path":".github/workflows/siv-governance-evaluate.yml","event":"pull_request","created_at":"2025-01-01T00:00:02Z","run_attempt":1,"pull_requests":[{"number":7}],"html_url":"https://github.com/acme/app/actions/runs/13"}'
    fi
    printf '%s\n' ']}]'
    ;;
  *'/actions/runs/12/attempts/2/jobs?per_page=100')
    printf '%s\n' '[{"jobs":[{"name":"evaluate","completed_at":"2025-01-01T00:00:06Z","conclusion":"success"}]}]'
    ;;
  *'/actions/runs/12/attempts/1/jobs?per_page=100')
    printf '%s\n' '[{"jobs":[{"name":"evaluate","completed_at":"2025-01-01T00:00:02Z","conclusion":"success"}]}]'
    ;;
  *'/actions/runs/13/attempts/1/jobs?per_page=100')
    printf '%s\n' '[{"jobs":[{"name":"evaluate","completed_at":"2025-01-01T00:00:03Z","conclusion":"failure"}]}]'
    ;;
  *'/actions/runs/12/artifacts?per_page=100')
    cat <<'JSON'
[{"artifacts":[{"name":"governance-report-1","expired":false,"created_at":"2025-01-01T00:00:01Z","size_in_bytes":2048}]}]
JSON
    ;;
  'run download 12 --repo acme/app --name governance-report-1 --dir '*)
    cp "$SIV_TEST_GOVERNANCE_REPORT" "$9/governance-report.json"
    ;;
  *)
    echo "unexpected gh arguments: $*" >&2
    exit 1
    ;;
esac
"#;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn github_provider_authorizes_using_mocked_cli() {
    if let Some(path) = std::env::var_os("SIV_TEST_GOVERNANCE_REPORT") {
        authorize_in_child(PathBuf::from(path));
        return;
    }

    let root = Fixture(std::env::temp_dir().join(format!("siv-gh-smoke-{}", std::process::id())));
    fs::create_dir(&root.0).unwrap();
    let gh = root.0.join("gh");
    fs::write(&gh, MOCK_GH).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();

    for case in ["approved", "failed", "changed_workflow", "restricted"] {
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "github_provider_authorizes_using_mocked_cli",
                "--nocapture",
            ])
            .env("PATH", format!("{}:/usr/bin:/bin", root.0.display()))
            .env("SIV_TEST_GOVERNANCE_CASE", case)
            .env("SIV_GOVERNANCE_EVALUATION_BLOB", "d".repeat(40))
            .env(
                "SIV_TEST_GOVERNANCE_REPORT",
                root.0.join("test-report.json"),
            )
            .env_remove("SIV_GOVERNANCE_EVALUATION_WORKFLOW")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{case}\n{}\n{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }
}

fn authorize_in_child(path: PathBuf) {
    let mut policy = EffectivePolicy::default();
    policy.approvals.mode = ApprovalMode::Implicit;
    policy.approvals.require_pr_approval = true;
    let mut report = EvaluationReport::new(RevisionContext {
        repository: Some("acme/app".into()),
        pr: Some(7),
        base_sha: "a".repeat(40),
        head_sha: "b".repeat(40),
        merge_sha: Some("c".repeat(40)),
    });
    report.validation_options.l1 = true;
    report.validation_exit_code = Some(ExitCode::Pass);
    report.requests.push(Request::new(
        &report.context,
        Scope {
            rule: Some("rule".into()),
            backend: Some("declarative".into()),
            operation: "verifier_weakening".into(),
        },
        policy.request(Decision::RequireApproval),
        json!({"rule": "rule"}),
        json!({"coverage_lost": 1}),
    ));
    fs::write(path, serde_json::to_vec(&report).unwrap()).unwrap();

    let result = authorize(
        &report,
        &AuthorizationContext {
            repository: "acme/app".into(),
            pr: 7,
        },
        Mode::Enforce,
        &GitHubProvider::new(),
    );
    match std::env::var("SIV_TEST_GOVERNANCE_CASE").unwrap().as_str() {
        "failed" | "changed_workflow" => {
            assert_eq!(result.status, Status::PendingApproval, "{result:#?}");
            assert!(result.requests[0].requirements[0].voters.is_empty());
            return;
        }
        "restricted" => {
            assert_eq!(result.status, Status::Inconclusive, "{result:#?}");
            assert!(format!("{result:?}").contains("Metadata: read"));
            return;
        }
        _ => {}
    }
    assert_eq!(result.status, Status::Passed, "{result:#?}");
    let request = &result.requests[0];
    assert!(request.pr_approval.satisfied);
    assert_eq!(request.requirements[0].voters[0].id, "41");
    assert!(
        request
            .approvals
            .iter()
            .any(|approval| approval.identity.id == "10"
                && approval.validity == siv_governance::authorization::ApprovalValidity::Revoked)
    );
}
