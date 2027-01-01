use serde_json::json;
use siv_governance::authorization::*;
use siv_governance::policy::{
    ApprovalMode, ApproverGroup, Decision, EffectivePolicy, Origin, Policy, PolicyCatalog,
    Protection, Requirement, RuleCatalogEntry,
};
use siv_governance::report::{EvaluationReport, ExitCode, RevisionContext};
use siv_governance::requests::{Request, Scope};
use siv_ir::GovernanceDecl;
use siv_ir::ast::Declaration;
use std::collections::{BTreeMap, BTreeSet};

fn declaration(source: &str) -> GovernanceDecl {
    let file = siv_lang::parse_file("siv/governance.siv", source).unwrap();
    let Declaration::Governance(decl) = file.declarations.into_iter().next().unwrap() else {
        panic!("expected governance declaration");
    };
    decl
}

fn catalog() -> PolicyCatalog {
    PolicyCatalog {
        rulesets: BTreeSet::from(["tenant-controls".into()]),
        rules: BTreeMap::from([
            (
                "multi_tenant.column".into(),
                RuleCatalogEntry {
                    ruleset: Some("tenant-controls".into()),
                    strict_backends: BTreeSet::from(["program".into()]),
                    has_declarative: true,
                },
            ),
            (
                "multi_tenant.opaque".into(),
                RuleCatalogEntry {
                    ruleset: Some("tenant-controls".into()),
                    strict_backends: BTreeSet::from(["program".into()]),
                    has_declarative: false,
                },
            ),
        ]),
    }
}

#[test]
fn property_inheritance_resolves_aliases_and_enforces_backend_minimum() {
    let source = declaration(
        r#"
      governance app {
        approvers architecture { github.team "Acme/Architects" }
        approvers security { github.team "Acme/Security" }
        approvals { mode implicit allow_self_approval false require_pr_approval true }
        default { protection observational approvals { distinct_approvers false } }
        ruleset "tenant-controls" {
          approvals { require 1 from architecture require 1 from security }
        }
        rule multi_tenant.column { exceptions deny approvals {} }
        governance_changes {
          decision require approval
          approvals { mode explicit require 1 from security }
        }
      }
    "#,
    );
    let policy = Policy::resolve(Some(&source), &catalog()).unwrap();
    let declarative = policy.rule("multi_tenant.column", "declarative").unwrap();
    assert_eq!(declarative.protection, Protection::Observational);
    assert_eq!(declarative.exceptions, Decision::Deny);
    assert_eq!(declarative.approvals.mode, ApprovalMode::Implicit);
    assert!(!declarative.approvals.allow_self_approval);
    assert!(declarative.approvals.require_pr_approval);
    assert!(!declarative.approvals.distinct_approvers);
    assert_eq!(declarative.approvals.requirements.len(), 2);
    assert_eq!(
        declarative.approvals.requirements[0].from,
        ApproverGroup::GithubTeam("acme/architects".into())
    );
    assert_eq!(
        declarative.origins.requirements,
        Origin::Ruleset("tenant-controls".into())
    );
    assert_eq!(
        declarative.exception_request().origins.decision,
        Origin::Rule("multi_tenant.column".into())
    );

    let program = policy.rule("multi_tenant.column", "program").unwrap();
    assert_eq!(program.protection, Protection::Strict);
    assert_eq!(program.origins.protection, Origin::EngineMinimum);
    let new_rule = policy.rule_in_ruleset("new", Some("tenant-controls"), "declarative", false);
    assert_eq!(
        new_rule.approvals.requirements,
        declarative.approvals.requirements
    );

    let changes = policy.governance_changes();
    assert_eq!(changes.decision, Decision::RequireApproval);
    assert_eq!(changes.mode, ApprovalMode::Explicit);
    assert!(!changes.allow_self_approval);
    assert_eq!(
        changes.requirements,
        vec![Requirement {
            count: 1,
            from: ApproverGroup::GithubTeam("acme/security".into())
        }]
    );
}

#[test]
fn rejects_invalid_policy_and_preserves_bootstrap_minimum() {
    let default = Policy::resolve(None, &catalog())
        .unwrap()
        .governance_changes();
    assert_eq!(default.mode, ApprovalMode::Explicit);
    assert!(default.allow_self_approval);
    assert!(default.distinct_approvers);
    assert!(!default.require_pr_approval);
    assert_eq!(
        default.requirements,
        vec![Requirement {
            count: 1,
            from: ApproverGroup::RepositoryWriters
        }]
    );

    for (policy, expected) in [
        (
            "governance app { governance_changes allow }",
            "require at least one approval",
        ),
        (
            "governance app { ruleset unknown {} }",
            "unknown ruleset dependency alias",
        ),
        ("governance app { rule unknown {} }", "unknown rule"),
        (
            "governance app { approvals { require 1 from missing } }",
            "unknown approver group",
        ),
        (
            "governance app { approvers a { github.user \"amy\" } approvals { require 2 from a } }",
            "impossible quorum",
        ),
        (
            "governance app { approvers a { github.user \"Amy\" } approvers b { github.user \"amy\" } approvals { require 1 from a require 1 from b } }",
            "duplicate approval requirement",
        ),
        (
            "governance app { rule multi_tenant.opaque { protection observational } }",
            "requires strict protection",
        ),
    ] {
        let error = Policy::resolve(Some(&declaration(policy)), &catalog()).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(&*error.span.file, "siv/governance.siv");
    }

    assert!(
        siv_lang::parse_file(
            "siv/governance.siv",
            "governance app { approvals { mode explicit mode implicit } }"
        )
        .is_err()
    );
    assert!(
        siv_lang::parse_file(
            "siv/governance.siv",
            "governance app { default {} default {} }"
        )
        .is_err()
    );
    assert!(
        siv_lang::parse_file(
            "siv/governance.siv",
            "governance app { approvals { require 0 from repository.writers } }"
        )
        .is_err()
    );
}

fn identity(id: &str, login: &str) -> Identity {
    Identity {
        id: id.into(),
        login: login.into(),
    }
}

fn context() -> RevisionContext {
    RevisionContext {
        repository: Some("acme/app".into()),
        pr: Some(7),
        base_sha: "base".into(),
        head_sha: "head".into(),
        merge_sha: Some("merge".into()),
    }
}

fn checked_context() -> AuthorizationContext {
    AuthorizationContext {
        repository: "Acme/App".into(),
        pr: 7,
    }
}

fn scoped_request(context: &RevisionContext, rule: &str, policy: &EffectivePolicy) -> Request {
    Request::new(
        context,
        Scope {
            rule: Some(rule.into()),
            backend: Some("declarative".into()),
            operation: "verifier_weakening".into(),
        },
        policy.request(Decision::RequireApproval),
        json!({"before": 1, "after": 0}),
        json!({"coverage": {"lost": ["x"]}}),
    )
}

fn evaluation(policy: &EffectivePolicy) -> EvaluationReport {
    let mut report = EvaluationReport::new(context());
    report.validation_options.l1 = true;
    report.validation_exit_code = Some(ExitCode::Pass);
    report
        .requests
        .push(scoped_request(&report.context, "rule", policy));
    report
}

#[derive(Default)]
struct FakeProvider {
    live: Option<PullRequest>,
    comments: Vec<Comment>,
    reviews: Vec<Review>,
    history: Vec<HistoricalEvaluation>,
    eligible: BTreeMap<ApproverGroup, BTreeSet<String>>,
    comment_error: Option<ProviderError>,
}

impl FakeProvider {
    fn writer(id: &str) -> Self {
        Self {
            eligible: BTreeMap::from([(
                ApproverGroup::RepositoryWriters,
                BTreeSet::from([id.into()]),
            )]),
            ..Self::default()
        }
    }

    fn decide(&self, report: &EvaluationReport) -> AuthorizationResult {
        authorize(report, &checked_context(), Mode::Enforce, self)
    }
}

impl ApprovalProvider for FakeProvider {
    fn pull_request(&self, _: &AuthorizationContext) -> ProviderResult<PullRequest> {
        Ok(self.live.clone().unwrap_or(PullRequest {
            context: context(),
            author: identity("author-id", "author"),
            review_decision: None,
        }))
    }

    fn comments(&self, _: &AuthorizationContext) -> ProviderResult<Vec<Comment>> {
        if let Some(error) = &self.comment_error {
            return Err(error.clone());
        }
        Ok(self.comments.clone())
    }

    fn reviews(&self, _: &AuthorizationContext) -> ProviderResult<Vec<Review>> {
        Ok(self.reviews.clone())
    }

    fn historical_evaluations(
        &self,
        _: &AuthorizationContext,
        _: &str,
        _: u64,
    ) -> ProviderResult<Vec<HistoricalEvaluation>> {
        Ok(self.history.clone())
    }

    fn eligible(
        &self,
        _: &AuthorizationContext,
        group: &ApproverGroup,
        person: &Identity,
    ) -> ProviderResult<bool> {
        Ok(self
            .eligible
            .get(group)
            .is_some_and(|members| members.contains(&person.id)))
    }
}

fn comment(id: &str, time: u64, body: impl Into<String>) -> Comment {
    Comment {
        author: identity(id, "reviewer"),
        body: body.into(),
        created_at: time,
        edited_at: None,
        reference: format!("comment-{id}-{time}"),
    }
}

fn review(id: &str, head: &str, time: u64) -> Review {
    Review {
        author: identity(id, "reviewer"),
        state: ReviewState::Approved,
        submitted_at: time,
        head_sha: head.into(),
        reference: format!("review-{id}-{time}"),
    }
}

fn history(report: Option<EvaluationReport>, completed_at: u64) -> HistoricalEvaluation {
    HistoricalEvaluation {
        report,
        completed_at,
        head_sha: "head".into(),
        reference: format!("artifact-{completed_at}"),
    }
}

#[test]
fn legacy_pass_without_consistency_cannot_authorize_or_collect_votes() {
    let mut report = evaluation(&EffectivePolicy::default());
    report.validation_options.l1 = false;
    let mut provider = FakeProvider::writer("writer");
    provider.comments.push(comment(
        "writer",
        1,
        format!("/siv approve {}", report.requests[0].id),
    ));
    let result = provider.decide(&report);
    assert_eq!(result.status, Status::Inconclusive);
    assert!(result.requests[0].approvals.is_empty());
    report.requests.clear();
    assert_eq!(provider.decide(&report).exit_code(), 2);
}

#[test]
fn candidate_validation_is_required_even_without_requests_or_with_all_votes() {
    let mut report = evaluation(&EffectivePolicy::default());
    let mut provider = FakeProvider::writer("writer");
    provider.comments.push(comment(
        "writer",
        1,
        format!("/siv approve {}", report.requests[0].id),
    ));
    for with_request in [true, false] {
        if !with_request {
            report.requests.clear();
        }
        for (code, status, exit) in [
            (Some(ExitCode::Pass), Status::Passed, 0),
            (Some(ExitCode::Fail), Status::Denied, 1),
            (Some(ExitCode::NoEvidence), Status::Inconclusive, 2),
            (Some(ExitCode::Error), Status::Error, 3),
            (None, Status::Inconclusive, 2),
        ] {
            report.validation_exit_code = code;
            let result = provider.decide(&report);
            assert_eq!(result.status, status, "{result:#?}");
            assert_eq!(result.exit_code(), exit);
            assert_eq!(result.validation_exit_code, code);
            if matches!(code, Some(ExitCode::Pass | ExitCode::Fail)) {
                assert_eq!(result.counts.passed, report.requests.len());
            } else {
                assert_eq!(result.counts.inconclusive, report.requests.len());
                assert!(result.requests.iter().all(|r| r.approvals.is_empty()));
            }
        }
    }
}

#[test]
fn an_incomplete_comparison_with_a_passing_candidate_cannot_supply_approvals() {
    let mut report = evaluation(&EffectivePolicy::default());
    let mut provider = FakeProvider::writer("writer");
    provider.comments.push(comment(
        "writer",
        1,
        format!("/siv approve {}", report.requests[0].id),
    ));
    report.complete = false;
    let result = provider.decide(&report);
    assert_eq!(result.status, Status::Inconclusive);
    assert_eq!(result.requests[0].status, Status::Inconclusive);
    assert!(result.requests[0].approvals.is_empty());
    assert_eq!(
        result.requests[0].pending_reasons,
        ["INCOMPLETE_EVALUATION"]
    );

    report.complete = true;
    assert_eq!(provider.decide(&report).status, Status::Passed);
}

#[test]
fn full_commands_strict_first_line_and_edited_approvals_are_ignored() {
    let report = evaluation(&EffectivePolicy::default());
    let request = &report.requests[0];
    let mut provider = FakeProvider::writer("writer");
    let command = format!("/siv approve {}", request.id);
    provider.comments = vec![
        comment("writer", 1, format!("LGTM\n{command}")),
        comment("writer", 2, format!("{command} and another command")),
        comment("writer", 3, format!("/siv approve {}", &request.id[..12])),
        comment("writer", 4, format!(" {command}")),
        Comment {
            edited_at: Some(5),
            ..comment("writer", 5, &command)
        },
        comment("other", 6, &command),
    ];
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
    provider
        .comments
        .push(comment("writer", 7, format!("{command}\nReview notes")));
    assert_eq!(provider.decide(&report).status, Status::Passed);
}

#[test]
fn revoke_wins_ties_and_only_the_same_identity_can_reapprove() {
    let report = evaluation(&EffectivePolicy::default());
    let id = &report.requests[0].id;
    let mut provider = FakeProvider::writer("writer");
    provider.comments = vec![
        comment("writer", 2, format!("/siv approve {id}")),
        Comment {
            edited_at: Some(2),
            ..comment("writer", 1, "/siv revoke all")
        },
        comment("other", 3, format!("/siv approve {id}")),
    ];
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
    provider
        .comments
        .push(comment("writer", 4, format!("/siv approve {id}")));
    provider
        .comments
        .push(comment("other", 5, "/siv revoke all"));
    assert_eq!(provider.decide(&report).status, Status::Passed);
    provider.eligible.clear();
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
}

#[test]
fn implicit_votes_require_unique_prior_current_fingerprint_and_cannot_undo_revoke() {
    let mut policy = EffectivePolicy::default();
    policy.approvals.mode = ApprovalMode::Implicit;
    let report = evaluation(&policy);
    let current = &report.requests[0];
    let mut provider = FakeProvider::writer("writer");
    provider.reviews = vec![review("writer", "head", 10)];
    provider.history = vec![history(Some(report.clone()), 10)];
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);

    let mut original = report.clone();
    original.context.base_sha = "earlier-base".into();
    original.context.merge_sha = None;
    provider.history = vec![history(Some(original.clone()), 5)];
    assert_eq!(provider.decide(&report).status, Status::Passed);
    for code in [None, Some(ExitCode::NoEvidence), Some(ExitCode::Error)] {
        let mut interrupted = original.clone();
        interrupted.validation_exit_code = code;
        provider.history.push(history(Some(interrupted), 6));
        assert_eq!(provider.decide(&report).status, Status::PendingApproval);
        provider.history.pop();
    }
    let mut incomplete = original.clone();
    incomplete.complete = false;
    provider.history.push(history(Some(incomplete), 6));
    let decision = provider.decide(&report);
    assert_eq!(decision.status, Status::PendingApproval);
    assert!(
        decision.requests[0]
            .pending_reasons
            .contains(&"TRUSTED_REVIEW_EVALUATION_REQUIRED".into())
    );
    provider.history.pop();
    provider.history.push(history(Some(original.clone()), 5));
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
    provider.history.pop();

    provider.history.push(history(None, 6));
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
    provider.history.pop();
    provider.reviews[0].state = ReviewState::Dismissed;
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
    provider.reviews[0].state = ReviewState::Approved;

    provider
        .comments
        .push(comment("writer", 6, "/siv revoke all"));
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
    provider.comments.push(comment(
        "writer",
        11,
        format!("/siv approve {}", current.id),
    ));
    assert_eq!(provider.decide(&report).status, Status::Passed);

    provider.comments.clear();
    original.requests[0] = scoped_request(&original.context, "other-rule", &policy);
    provider.history = vec![history(Some(original), 5)];
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
}

#[test]
fn overlapping_quorums_use_distinct_identities_and_find_feasible_assignments() {
    let group_a = ApproverGroup::GithubTeam("acme/a".into());
    let group_b = ApproverGroup::GithubTeam("acme/b".into());
    let mut policy = EffectivePolicy::default();
    policy.approvals.requirements = vec![
        Requirement {
            from: group_a.clone(),
            count: 1,
        },
        Requirement {
            from: group_b.clone(),
            count: 1,
        },
    ];
    let report = evaluation(&policy);
    let command = format!("/siv approve {}", report.requests[0].id);
    let mut provider = FakeProvider {
        eligible: BTreeMap::from([
            (group_a, BTreeSet::from(["overlap".into(), "single".into()])),
            (group_b, BTreeSet::from(["overlap".into()])),
        ]),
        comments: vec![
            comment("overlap", 1, &command),
            Comment {
                author: identity("overlap", "renamed"),
                ..comment("overlap", 2, &command)
            },
        ],
        ..FakeProvider::default()
    };
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
    provider.comments.push(comment("single", 3, &command));
    assert_eq!(provider.decide(&report).status, Status::Passed);

    policy.approvals.distinct_approvers = false;
    let report = evaluation(&policy);
    provider.comments = vec![comment(
        "overlap",
        1,
        format!("/siv approve {}", report.requests[0].id),
    )];
    assert_eq!(provider.decide(&report).status, Status::Passed);
}

#[test]
fn self_approval_is_checked_by_id_and_current_pr_approval_is_independent() {
    let mut policy = EffectivePolicy::default();
    policy.approvals.require_pr_approval = true;
    let report = evaluation(&policy);
    let mut provider = FakeProvider::writer("author-id");
    provider
        .eligible
        .get_mut(&ApproverGroup::RepositoryWriters)
        .unwrap()
        .insert("writer".into());
    provider.comments = vec![comment(
        "author-id",
        1,
        format!("/siv approve {}", report.requests[0].id),
    )];
    provider.reviews = vec![review("writer", "old-head", 2)];
    let result = provider.decide(&report);
    assert_eq!(result.status, Status::PendingApproval);
    assert!(result.requests[0].requirements[0].satisfied);
    assert!(!result.requests[0].pr_approval.satisfied);
    provider.reviews.push(review("writer", "head", 3));
    assert_eq!(provider.decide(&report).status, Status::Passed);

    provider
        .eligible
        .get_mut(&ApproverGroup::RepositoryWriters)
        .unwrap()
        .insert("reviewer".into());
    provider.reviews.push(Review {
        state: ReviewState::ChangesRequested,
        ..review("reviewer", "head", 4)
    });
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
    provider.reviews.push(review("reviewer", "head", 5));
    assert_eq!(provider.decide(&report).status, Status::Passed);

    policy.approvals.allow_self_approval = false;
    let report = evaluation(&policy);
    provider.comments = vec![comment(
        "author-id",
        1,
        format!("/siv approve {}", report.requests[0].id),
    )];
    assert_eq!(provider.decide(&report).status, Status::PendingApproval);
}

#[test]
fn precedence_and_exit_codes_keep_technical_and_stale_results_distinct() {
    let policy = EffectivePolicy::default();
    let mut report = evaluation(&policy);
    report.complete = false;
    let scope = Scope {
        rule: None,
        backend: None,
        operation: "governance_changes".into(),
    };
    report.requests.push(Request::new(
        &report.context,
        scope,
        policy.request(Decision::Deny),
        json!({}),
        json!({}),
    ));
    let mut provider = FakeProvider::writer("writer");
    assert_eq!(provider.decide(&report).status, Status::Denied);
    provider.comment_error = Some(ProviderError::Inconclusive("forbidden".into()));
    report.complete = true;
    let mixed = provider.decide(&report);
    assert_eq!(mixed.status, Status::Denied);
    assert!(!mixed.complete);
    provider.comment_error = Some(ProviderError::Technical("transport".into()));
    let audited = authorize(&report, &checked_context(), Mode::Audit, &provider);
    assert_eq!(audited.status, Status::Error);
    assert_eq!(audited.exit_code(), 3);

    provider.live = Some(PullRequest {
        context: RevisionContext {
            merge_sha: Some("different-merge".into()),
            ..context()
        },
        author: identity("author-id", "author"),
        review_decision: None,
    });
    assert_eq!(provider.decide(&report).status, Status::Inconclusive);
    let audited = authorize(&report, &checked_context(), Mode::Audit, &provider);
    assert_eq!(audited.exit_code(), 0);

    report.requests[0].change = json!({"tampered": true});
    assert_eq!(provider.decide(&report).status, Status::Error);
}

#[test]
fn fingerprint_ignores_revision_churn_but_binds_changes_evidence_context_and_policy() {
    let policy = EffectivePolicy::default();
    let report = evaluation(&policy);
    let request = &report.requests[0];
    let moved = RevisionContext {
        head_sha: "new-head".into(),
        merge_sha: None,
        ..context()
    };
    assert_eq!(
        request.fingerprint,
        scoped_request(&moved, "rule", &policy).fingerprint
    );
    let other_pr = RevisionContext {
        pr: Some(8),
        ..moved
    };
    assert_ne!(
        request.fingerprint,
        scoped_request(&other_pr, "rule", &policy).fingerprint
    );

    let second = Request::new(
        &report.context,
        request.scope.clone(),
        request.policy.clone(),
        json!({"before": 2, "after": 0}),
        request.evidence.clone(),
    );
    assert_ne!(request.fingerprint, second.fingerprint);
    assert_eq!(request.evidence_fingerprint, second.evidence_fingerprint);
    let mut changed_evidence = request.clone();
    changed_evidence.evidence = json!({"coverage":{"lost":["y"]}});
    let mut altered = report.clone();
    altered.requests[0] = changed_evidence;
    assert!(altered.validate().is_err());

    let mut changed = policy;
    changed.approvals.allow_self_approval = false;
    assert_ne!(
        request.fingerprint,
        scoped_request(&report.context, "rule", &changed).fingerprint
    );
}
