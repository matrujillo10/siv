use crate::policy::{ApprovalMode, ApproverGroup, Decision, RequestPolicy};
use crate::report::{
    EvaluationReport, ExitCode, RevisionContext, SCHEMA_VERSION, ValidationOptions,
};
use crate::requests::{Request, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationContext {
    pub repository: String,
    pub pr: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Audit,
    Enforce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Status {
    Passed,
    PendingApproval,
    Inconclusive,
    Denied,
    Error,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusCounts {
    pub passed: usize,
    pub pending_approval: usize,
    pub inconclusive: usize,
    pub denied: usize,
    pub error: usize,
}

impl StatusCounts {
    fn record(&mut self, status: Status) {
        *match status {
            Status::Passed => &mut self.passed,
            Status::PendingApproval => &mut self.pending_approval,
            Status::Inconclusive => &mut self.inconclusive,
            Status::Denied => &mut self.denied,
            Status::Error => &mut self.error,
        } += 1;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorizationResult {
    pub schema_version: u32,
    pub context: RevisionContext,
    pub evaluated_at: Option<String>,
    pub mode: Mode,
    pub complete: bool,
    pub validation_options: ValidationOptions,
    pub validation_exit_code: Option<ExitCode>,
    pub status: Status,
    pub counts: StatusCounts,
    pub requests: Vec<RequestResult>,
    pub diagnostics: Vec<String>,
}

impl AuthorizationResult {
    pub fn new(report: &EvaluationReport, mode: Mode) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            context: report.context.clone(),
            evaluated_at: report.evaluated_at.clone(),
            mode,
            complete: report.complete,
            validation_options: report.validation_options,
            validation_exit_code: report.validation_exit_code,
            status: Status::Passed,
            counts: StatusCounts::default(),
            requests: Vec::new(),
            diagnostics: report.diagnostics.clone(),
        }
    }

    pub fn exit_code(&self) -> i32 {
        match (self.mode, self.status) {
            (_, Status::Error) => 3,
            (Mode::Audit, _) | (_, Status::Passed) => 0,
            (_, Status::Denied | Status::PendingApproval) => 1,
            (_, Status::Inconclusive) => 2,
        }
    }

    fn block(&mut self, status: Status, reason: impl Into<String>) {
        self.status = self.status.max(status);
        self.complete &= !matches!(status, Status::Inconclusive | Status::Error);
        self.diagnostics.push(reason.into());
    }

    fn record(&mut self, request: RequestResult) {
        self.counts.record(request.status);
        self.status = self.status.max(request.status);
        self.complete &= !matches!(request.status, Status::Inconclusive | Status::Error);
        self.requests.push(request);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestResult {
    pub id: String,
    pub fingerprint: String,
    #[serde(flatten)]
    pub scope: Scope,
    pub decision: Decision,
    pub status: Status,
    pub evidence: Value,
    pub evidence_fingerprint: String,
    pub requirements: Vec<QuorumResult>,
    pub approvals: Vec<ApprovalRecord>,
    pub pr_approval: PrApprovalResult,
    pub pending_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuorumResult {
    pub from: ApproverGroup,
    pub required: u32,
    pub received: u32,
    pub satisfied: bool,
    pub voters: Vec<Identity>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrApprovalResult {
    pub required: bool,
    pub satisfied: bool,
    pub decision: Option<ReviewDecision>,
    pub references: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub id: String,
    pub login: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

#[derive(Debug, Clone)]
pub struct PullRequest {
    pub context: RevisionContext,
    pub author: Identity,
    pub review_decision: Option<ReviewDecision>,
}

/// Timestamps are UTC seconds. Provider ordering ties between approval and revocation
/// are resolved in favor of revocation.
#[derive(Debug, Clone)]
pub struct Comment {
    /// The actor that wrote the current command text. For an edited comment, use
    /// the trusted editor identity so a moderator can revoke only their own vote.
    pub author: Identity,
    pub body: String,
    pub created_at: u64,
    pub edited_at: Option<u64>,
    pub reference: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Dismissed,
    Commented,
}

#[derive(Debug, Clone)]
pub struct Review {
    pub author: Identity,
    pub state: ReviewState,
    pub submitted_at: u64,
    pub head_sha: String,
    pub reference: String,
}

#[derive(Debug, Clone)]
pub struct HistoricalEvaluation {
    pub completed_at: u64,
    pub head_sha: String,
    /// An expired or missing artifact can still identify the latest evaluation.
    pub report: Option<EvaluationReport>,
    pub reference: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalValidity {
    Eligible,
    Ineligible,
    Revoked,
    Unavailable,
    Edited,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub identity: Identity,
    pub reference: String,
    pub mode: ApprovalMode,
    pub validity: ApprovalValidity,
    pub historical_evaluation: Option<String>,
}

#[derive(Debug, Clone, Error)]
pub enum ProviderError {
    #[error("{0}")]
    Inconclusive(String),
    #[error("{0}")]
    Technical(String),
}

impl ProviderError {
    fn status(&self) -> Status {
        match self {
            Self::Inconclusive(_) => Status::Inconclusive,
            Self::Technical(_) => Status::Error,
        }
    }
}

pub type ProviderResult<T> = Result<T, ProviderError>;

/// Implementations normalize provider identifiers and supply current eligibility,
/// effective review states and trusted historical artifact metadata.
pub trait ApprovalProvider {
    fn pull_request(&self, context: &AuthorizationContext) -> ProviderResult<PullRequest>;
    fn comments(&self, context: &AuthorizationContext) -> ProviderResult<Vec<Comment>>;
    fn reviews(&self, context: &AuthorizationContext) -> ProviderResult<Vec<Review>>;
    fn eligible(
        &self,
        context: &AuthorizationContext,
        group: &ApproverGroup,
        identity: &Identity,
    ) -> ProviderResult<bool>;
    fn historical_evaluations(
        &self,
        context: &AuthorizationContext,
        head_sha: &str,
        before: u64,
    ) -> ProviderResult<Vec<HistoricalEvaluation>>;
}

pub fn authorize(
    report: &EvaluationReport,
    context: &AuthorizationContext,
    mode: Mode,
    provider: &dyn ApprovalProvider,
) -> AuthorizationResult {
    let mut result = AuthorizationResult::new(report, mode);
    if let Err(error) = report.validate() {
        result.block(Status::Error, error);
        return result;
    }
    if !same_pr(&report.context, context)
        || report.context.base_sha.is_empty()
        || report.context.head_sha.is_empty()
    {
        result.block(
            Status::Inconclusive,
            "evaluation does not identify this repository, pull request and revision pair",
        );
        return result;
    }
    let pull = match provider.pull_request(context) {
        Ok(pull) => pull,
        Err(error) => {
            result.block(error.status(), error.to_string());
            return result;
        }
    };
    if !same_pr(&pull.context, context)
        || pull.context.base_sha != report.context.base_sha
        || pull.context.head_sha != report.context.head_sha
        || report.context.merge_sha.is_some() && pull.context.merge_sha != report.context.merge_sha
    {
        result.block(
            Status::Inconclusive,
            "evaluation does not match the live pull request revisions",
        );
        return result;
    }
    if !report.complete {
        result.block(Status::Inconclusive, "evaluation evidence is incomplete");
    }
    if !report.validation_options.l1 {
        result.block(
            Status::Inconclusive,
            "candidate consistency was not required. Regenerate the evaluation with L1",
        );
    }
    // A vote covers a verifier change, never a failing application invariant.
    match report.validation_exit_code {
        Some(ExitCode::Pass) => {}
        Some(ExitCode::Fail) => result.block(Status::Denied, "candidate validation failed"),
        Some(ExitCode::NoEvidence) => {
            result.block(Status::Inconclusive, "candidate validation lacks evidence")
        }
        Some(ExitCode::Error) => result.block(Status::Error, "candidate validation error"),
        None => result.block(Status::Inconclusive, "candidate validation is missing"),
    }
    let supports_votes = report.supports_votes();
    let requires_votes = supports_votes
        && report
            .requests
            .iter()
            .any(|request| request.policy.decision == Decision::RequireApproval);
    let requires_reviews = requires_votes
        && report.requests.iter().any(|request| {
            request.policy.decision == Decision::RequireApproval
                && (request.policy.require_pr_approval
                    || request.policy.mode == ApprovalMode::Implicit)
        });
    let comments = if requires_votes {
        provider.comments(context)
    } else {
        Ok(Vec::new())
    };
    let reviews = if requires_reviews {
        provider.reviews(context)
    } else {
        Ok(Vec::new())
    };
    let mut session = AuthorizationSession {
        context,
        provider,
        pull,
        comments,
        reviews,
        eligibility: BTreeMap::new(),
        history: BTreeMap::new(),
    };
    for request in &report.requests {
        result.record(session.authorize_request(request, supports_votes));
    }
    result
}

type HistoryKey = (String, u64);
type HistoricalFingerprints = Option<(BTreeSet<String>, String)>;

struct AuthorizationSession<'a> {
    context: &'a AuthorizationContext,
    provider: &'a dyn ApprovalProvider,
    pull: PullRequest,
    comments: ProviderResult<Vec<Comment>>,
    reviews: ProviderResult<Vec<Review>>,
    eligibility: BTreeMap<(ApproverGroup, String), ProviderResult<bool>>,
    history: BTreeMap<HistoryKey, ProviderResult<HistoricalFingerprints>>,
}

impl AuthorizationSession<'_> {
    fn authorize_request(&mut self, request: &Request, supports_votes: bool) -> RequestResult {
        let mut result = RequestResult {
            id: request.id.clone(),
            fingerprint: request.fingerprint.clone(),
            scope: request.scope.clone(),
            decision: request.policy.decision,
            status: Status::Passed,
            evidence: request.evidence.clone(),
            evidence_fingerprint: request.evidence_fingerprint.clone(),
            requirements: Vec::new(),
            approvals: Vec::new(),
            pr_approval: PrApprovalResult {
                required: request.policy.decision == Decision::RequireApproval
                    && request.policy.require_pr_approval,
                satisfied: true,
                decision: self.pull.review_decision,
                references: Vec::new(),
            },
            pending_reasons: Vec::new(),
        };
        match request.policy.decision {
            Decision::Allow => return result,
            Decision::Deny => {
                result.status = Status::Denied;
                result.pending_reasons.push("POLICY_DENIED".into());
                return result;
            }
            Decision::RequireApproval if !supports_votes => {
                result.status = Status::Inconclusive;
                result.pr_approval.satisfied = !result.pr_approval.required;
                result.pending_reasons.push("INCOMPLETE_EVALUATION".into());
                return result;
            }
            Decision::RequireApproval => {}
        }

        let mut errors = Vec::new();
        let mut unbound_review = false;
        let mut approvals = BTreeMap::new();
        match &self.comments {
            Ok(comments) => {
                apply_comments(comments, request, &mut approvals, &mut result.approvals)
            }
            Err(error) => errors.push(error.clone()),
        }
        if request.policy.mode == ApprovalMode::Implicit {
            match &self.reviews {
                Ok(reviews) => {
                    let reviews = current_reviews(reviews)
                        .into_values()
                        .cloned()
                        .collect::<Vec<_>>();
                    for review in reviews
                        .iter()
                        .filter(|review| review.state == ReviewState::Approved)
                    {
                        if !request.policy.allow_self_approval
                            && review.author.id == self.pull.author.id
                        {
                            continue;
                        }
                        let votes = approvals.entry(review.author.id.clone()).or_default();
                        if votes.explicit.is_some() || votes.revoke.is_some() {
                            continue;
                        }
                        match self.historical_fingerprints(review) {
                            Ok(Some((fingerprints, reference)))
                                if fingerprints.contains(&request.fingerprint) =>
                            {
                                votes.implicit = Some(Vote {
                                    identity: review.author.clone(),
                                    time: review.submitted_at,
                                    reference: review.reference.clone(),
                                    mode: ApprovalMode::Implicit,
                                    historical_evaluation: Some(reference.clone()),
                                });
                            }
                            Ok(_) => unbound_review = true,
                            Err(error) => errors.push(error.clone()),
                        }
                    }
                }
                Err(error) => errors.push(error.clone()),
            }
        }

        let mut candidates = Vec::new();
        for votes in approvals.into_values() {
            let vote = votes.explicit.or(votes.implicit);
            let revoked = votes.revoke.filter(|revoke| {
                vote.as_ref().is_none_or(|approve| {
                    approve.mode != ApprovalMode::Explicit || approve.time <= revoke.time
                })
            });
            if let Some(revoke) = revoked {
                result
                    .approvals
                    .push(revoke.record(ApprovalValidity::Revoked));
            } else if let Some(vote) = vote {
                let mut groups = Vec::new();
                let mut uncertain = false;
                if request.policy.allow_self_approval || vote.identity.id != self.pull.author.id {
                    for (index, requirement) in request.policy.requirements.iter().enumerate() {
                        match self.eligible(&requirement.from, &vote.identity) {
                            Ok(true) => groups.push(index),
                            Ok(false) => {}
                            Err(error) => {
                                errors.push(error);
                                uncertain = true;
                            }
                        }
                    }
                }
                let validity = if !groups.is_empty() {
                    ApprovalValidity::Eligible
                } else if uncertain {
                    ApprovalValidity::Unavailable
                } else {
                    ApprovalValidity::Ineligible
                };
                result.approvals.push(vote.clone().record(validity));
                if !groups.is_empty() {
                    candidates.push(Candidate {
                        identity: vote.identity,
                        groups,
                    });
                }
            }
        }

        result.requirements = fill_quorums(&request.policy, &candidates);
        if result.requirements.iter().any(|quorum| !quorum.satisfied) {
            result.status = Status::PendingApproval;
            result.pending_reasons.push("INSUFFICIENT_APPROVALS".into());
            if unbound_review {
                result
                    .pending_reasons
                    .push("TRUSTED_REVIEW_EVALUATION_REQUIRED".into());
            }
        }

        if result.pr_approval.required {
            match self.current_pr_approval() {
                Ok(references) => result.pr_approval.references = references,
                Err(error) => errors.push(error),
            }
            result.pr_approval.satisfied = !result.pr_approval.references.is_empty();
            if !result.pr_approval.satisfied {
                result.status = result.status.max(Status::PendingApproval);
                result.pending_reasons.push("PR_APPROVAL_REQUIRED".into());
            }
        }

        // Unavailable comment history may hide a revocation and is required even
        // when there are otherwise enough known votes.
        let unknown_revocations = self.comments.is_err();
        for error in errors {
            if error.status() == Status::Error
                || result.status != Status::Passed
                || unknown_revocations
            {
                result.status = result.status.max(error.status());
                result.pending_reasons.push(error.to_string());
            }
        }
        result.pending_reasons.sort();
        result.pending_reasons.dedup();
        result
    }

    fn eligible(&mut self, group: &ApproverGroup, identity: &Identity) -> ProviderResult<bool> {
        self.eligibility
            .entry((group.clone(), identity.id.clone()))
            .or_insert_with(|| self.provider.eligible(self.context, group, identity))
            .clone()
    }

    fn historical_fingerprints(
        &mut self,
        review: &Review,
    ) -> &ProviderResult<HistoricalFingerprints> {
        self.history
            .entry((review.head_sha.clone(), review.submitted_at))
            .or_insert_with(|| {
                let records = self.provider.historical_evaluations(
                    self.context,
                    &review.head_sha,
                    review.submitted_at,
                )?;
                select_historical(self.context, review, records)
            })
    }

    fn current_pr_approval(&mut self) -> ProviderResult<Vec<String>> {
        if self
            .pull
            .review_decision
            .is_some_and(|decision| decision != ReviewDecision::Approved)
        {
            return Ok(Vec::new());
        }
        let eligible_reviews = current_reviews(self.reviews.as_ref().map_err(Clone::clone)?)
            .into_values()
            .filter(|review| {
                (review.state == ReviewState::Approved
                    || (self.pull.review_decision.is_none()
                        && review.state == ReviewState::ChangesRequested))
                    && review.head_sha == self.pull.context.head_sha
                    && review.author.id != self.pull.author.id
            })
            .cloned()
            .collect::<Vec<_>>();

        let mut references = Vec::new();
        let mut unavailable = None;
        for review in eligible_reviews {
            match self.eligible(&ApproverGroup::RepositoryWriters, &review.author) {
                Ok(true) if review.state == ReviewState::ChangesRequested => return Ok(Vec::new()),
                Ok(true) => references.push(review.reference),
                Ok(false) => {}
                Err(error @ ProviderError::Technical(_)) => return Err(error),
                Err(error) => unavailable = Some(error),
            }
        }
        if (references.is_empty() || self.pull.review_decision.is_none())
            && let Some(error) = unavailable
        {
            return Err(error);
        }
        Ok(references)
    }
}

fn same_pr(live: &RevisionContext, trusted: &AuthorizationContext) -> bool {
    trusted.pr != 0
        && live.pr == Some(trusted.pr)
        && live
            .repository
            .as_ref()
            .is_some_and(|repo| repo.eq_ignore_ascii_case(&trusted.repository))
}

fn select_historical(
    context: &AuthorizationContext,
    review: &Review,
    records: Vec<HistoricalEvaluation>,
) -> ProviderResult<HistoricalFingerprints> {
    let mut records = records
        .into_iter()
        .filter(|record| {
            record.head_sha == review.head_sha && record.completed_at < review.submitted_at
        })
        .collect::<Vec<_>>();
    records.sort_by_key(|record| record.completed_at);
    let Some(latest) = records.pop() else {
        return Ok(None);
    };
    if records
        .last()
        .is_some_and(|record| record.completed_at == latest.completed_at)
    {
        return Ok(None);
    }
    let Some(report) = latest.report else {
        return Ok(None);
    };
    report.validate().map_err(ProviderError::Technical)?;
    if !report.supports_votes()
        || !same_pr(&report.context, context)
        || report.context.head_sha != review.head_sha
    {
        return Ok(None);
    }
    let fingerprints = report
        .requests
        .into_iter()
        .filter(|request| request.policy.decision == Decision::RequireApproval)
        .map(|request| request.fingerprint)
        .collect();
    Ok(Some((fingerprints, latest.reference)))
}

/// A substantive later review replaces the reviewer's earlier review state.
fn current_reviews(reviews: &[Review]) -> BTreeMap<&str, &Review> {
    let mut latest = BTreeMap::<&str, &Review>::new();
    for review in reviews
        .iter()
        .filter(|review| review.state != ReviewState::Commented)
    {
        let priority =
            |review: &Review| (review.submitted_at, review.state != ReviewState::Approved);
        let entry = latest.entry(&review.author.id).or_insert(review);
        if priority(review) > priority(entry) {
            *entry = review;
        }
    }
    latest
}

#[derive(Clone)]
struct Vote {
    identity: Identity,
    time: u64,
    reference: String,
    mode: ApprovalMode,
    historical_evaluation: Option<String>,
}

impl Vote {
    fn record(self, validity: ApprovalValidity) -> ApprovalRecord {
        ApprovalRecord {
            identity: self.identity,
            reference: self.reference,
            mode: self.mode,
            validity,
            historical_evaluation: self.historical_evaluation,
        }
    }
}

#[derive(Default)]
struct Votes {
    explicit: Option<Vote>,
    implicit: Option<Vote>,
    revoke: Option<Vote>,
}

fn apply_comments(
    comments: &[Comment],
    request: &Request,
    approvals: &mut BTreeMap<String, Votes>,
    ignored: &mut Vec<ApprovalRecord>,
) {
    for comment in comments {
        let Some((verb, target)) = command(&comment.body) else {
            continue;
        };
        if target != request.id
            && target != request.fingerprint
            && !(verb == "revoke" && target == "all")
        {
            continue;
        }

        let vote = Vote {
            identity: comment.author.clone(),
            time: comment.edited_at.unwrap_or(comment.created_at),
            reference: comment.reference.clone(),
            mode: ApprovalMode::Explicit,
            historical_evaluation: None,
        };
        if verb == "approve" && comment.edited_at.is_some() {
            ignored.push(vote.record(ApprovalValidity::Edited));
            continue;
        }
        let votes = approvals.entry(comment.author.id.clone()).or_default();
        let slot = if verb == "approve" {
            &mut votes.explicit
        } else {
            &mut votes.revoke
        };
        if slot.as_ref().is_none_or(|previous| {
            (vote.time, &vote.reference) > (previous.time, &previous.reference)
        }) {
            *slot = Some(vote);
        }
    }
}

fn command(body: &str) -> Option<(&str, &str)> {
    let first = body.lines().next()?;
    if !first.starts_with("/siv ") {
        return None;
    }
    let mut words = first.split_ascii_whitespace();
    let _ = words.next();
    let verb = words.next()?;
    let target = words.next()?;
    if words.next().is_some() || !matches!(verb, "approve" | "revoke") {
        return None;
    }
    if verb == "revoke" && target == "all" {
        return Some((verb, target));
    }
    let fingerprint = target.strip_prefix("GOV-").unwrap_or(target);
    (fingerprint.len() == 64
        && fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then_some((verb, target))
}

struct Candidate {
    identity: Identity,
    groups: Vec<usize>,
}

fn fill_quorums(policy: &RequestPolicy, candidates: &[Candidate]) -> Vec<QuorumResult> {
    let mut groups = vec![Vec::new(); policy.requirements.len()];
    if policy.distinct_approvers {
        // A capacity-constrained matching may reassign a prior voter to another
        // group, avoiding group-order dependent results for overlapping teams.
        for index in 0..candidates.len() {
            let mut visited = vec![false; groups.len()];
            assign_vote(index, &mut groups, &mut visited, policy, candidates);
        }
    } else {
        for (index, candidate) in candidates.iter().enumerate() {
            for group in &candidate.groups {
                groups[*group].push(index);
            }
        }
    }

    policy
        .requirements
        .iter()
        .zip(groups)
        .map(|(requirement, voters)| {
            let voters = voters
                .into_iter()
                .map(|index| candidates[index].identity.clone())
                .collect::<Vec<_>>();
            let received = u32::try_from(voters.len()).unwrap_or(u32::MAX);
            QuorumResult {
                from: requirement.from.clone(),
                required: requirement.count,
                received,
                satisfied: received >= requirement.count,
                voters,
            }
        })
        .collect()
}

fn assign_vote(
    voter: usize,
    groups: &mut [Vec<usize>],
    visited: &mut [bool],
    policy: &RequestPolicy,
    candidates: &[Candidate],
) -> bool {
    for &group in &candidates[voter].groups {
        if std::mem::replace(&mut visited[group], true) {
            continue;
        }
        if groups[group].len() < policy.requirements[group].count as usize {
            groups[group].push(voter);
            return true;
        }
        for position in 0..groups[group].len() {
            let current = groups[group][position];
            if assign_vote(current, groups, visited, policy, candidates) {
                groups[group][position] = voter;
                return true;
            }
        }
    }
    false
}
