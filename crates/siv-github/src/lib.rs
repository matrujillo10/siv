//! GitHub.com provider for SIV governance. Access is read-only and uses the current gh credentials.

mod api;
mod history;

use api::{Api, check_part, decode, parse_timestamp, repository_parts};
use serde::Deserialize;
use serde_json::Value;
use siv_governance::authorization::{
    ApprovalProvider, AuthorizationContext, Comment, HistoricalEvaluation, Identity, ProviderError,
    ProviderResult, PullRequest, Review, ReviewDecision, ReviewState,
};
use siv_governance::policy::ApproverGroup;
use siv_governance::report::RevisionContext;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

const REVIEW_DECISION: &str = r#"
query($owner:String!, $repo:String!, $pr:Int!) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$pr) { reviewDecision baseRefOid headRefOid }
  }
}
"#;

const PR_COMMENTS: &str = r#"
query($owner:String!, $repo:String!, $pr:Int!, $endCursor:String) {
  repository(owner:$owner, name:$repo) {
    pullRequest(number:$pr) {
      comments(first:100, after:$endCursor) {
        nodes {
          author {
            login
            __typename
            ... on User { databaseId }
            ... on Bot { databaseId }
          }
          editor {
            login
            __typename
            ... on User { databaseId }
            ... on Bot { databaseId }
          }
          body
          createdAt
          lastEditedAt
          url
        }
        pageInfo { hasNextPage endCursor }
      }
    }
  }
}
"#;

/// GitHub authorizations use `gh` and its normal authentication sources, including
/// `GH_TOKEN` and `GITHUB_TOKEN` in CI. Credentials are never serialized.
#[derive(Default)]
pub struct GitHubProvider {
    api: Api,
    team_members: RefCell<BTreeMap<String, ProviderResult<BTreeSet<u64>>>>,
    named_users: RefCell<BTreeMap<String, ProviderResult<Option<u64>>>>,
}

impl GitHubProvider {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Deserialize)]
struct Actor {
    id: u64,
    login: String,
}

impl Actor {
    fn identity(self) -> ProviderResult<Identity> {
        if self.id == 0 || self.login.is_empty() {
            return Err(ProviderError::Technical(
                "GitHub returned an invalid identity".into(),
            ));
        }
        Ok(Identity {
            id: self.id.to_string(),
            login: self.login,
        })
    }
}

#[derive(Deserialize)]
struct GitRef {
    sha: String,
}

#[derive(Deserialize)]
struct PullBase {
    sha: String,
    repo: Repository,
}

#[derive(Deserialize)]
struct Repository {
    full_name: String,
}

#[derive(Deserialize)]
struct Pull {
    number: u64,
    base: PullBase,
    head: GitRef,
    merge_commit_sha: Option<String>,
    user: Actor,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecisionData {
    review_decision: Option<GithubReviewDecision>,
    base_ref_oid: String,
    head_ref_oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GithubReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

impl From<GithubReviewDecision> for ReviewDecision {
    fn from(value: GithubReviewDecision) -> Self {
        match value {
            GithubReviewDecision::Approved => Self::Approved,
            GithubReviewDecision::ChangesRequested => Self::ChangesRequested,
            GithubReviewDecision::ReviewRequired => Self::ReviewRequired,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphActor {
    #[serde(rename = "__typename")]
    kind: String,
    database_id: Option<u64>,
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphComment {
    author: Option<GraphActor>,
    editor: Option<GraphActor>,
    body: String,
    created_at: String,
    last_edited_at: Option<String>,
    url: String,
}

#[derive(Deserialize)]
struct ReviewData {
    user: Option<Actor>,
    state: String,
    submitted_at: Option<String>,
    commit_id: Option<String>,
    html_url: String,
}

#[derive(Deserialize)]
struct Permission {
    user: Option<Actor>,
    permission: String,
}

impl ApprovalProvider for GitHubProvider {
    fn pull_request(&self, context: &AuthorizationContext) -> ProviderResult<PullRequest> {
        let base_path = repository_path(context)?;
        let pull: Pull = self
            .api
            .rest(&format!("{base_path}/pulls/{}", context.pr))?;
        let decision: DecisionData = decode(
            graphql_pull(&self.api.graphql(context, REVIEW_DECISION, false)?.remove(0))?.clone(),
            "pull request review decision",
        )?;
        if decision.base_ref_oid != pull.base.sha || decision.head_ref_oid != pull.head.sha {
            return Err(ProviderError::Inconclusive(
                "GitHub pull request revisions changed during authorization".into(),
            ));
        }
        Ok(PullRequest {
            context: RevisionContext {
                repository: Some(pull.base.repo.full_name),
                pr: Some(pull.number),
                base_sha: pull.base.sha,
                head_sha: pull.head.sha,
                merge_sha: pull.merge_commit_sha,
            },
            author: pull.user.identity()?,
            review_decision: decision.review_decision.map(ReviewDecision::from),
        })
    }

    fn comments(&self, context: &AuthorizationContext) -> ProviderResult<Vec<Comment>> {
        let mut comments = Vec::new();
        for page in self.api.graphql(context, PR_COMMENTS, true)? {
            let pull = graphql_pull(&page)?;
            let nodes = pull.pointer("/comments/nodes").ok_or_else(|| {
                ProviderError::Technical("GitHub response omitted pull request comments".into())
            })?;
            for data in decode::<Vec<GraphComment>>(nodes.clone(), "pull request comments")? {
                let writer = if data.last_edited_at.is_some() {
                    data.editor
                } else {
                    data.author
                };
                let Some(actor) = writer else { continue };
                if !matches!(actor.kind.as_str(), "User" | "Bot") {
                    continue;
                }
                let id = actor.database_id.ok_or_else(|| {
                    ProviderError::Technical("GitHub comment author had no account ID".into())
                })?;
                let created_at = parse_timestamp(&data.created_at)?;
                let edited_at = data
                    .last_edited_at
                    .as_deref()
                    .map(parse_timestamp)
                    .transpose()?;
                if edited_at.is_some_and(|at| at < created_at) {
                    return Err(ProviderError::Technical(
                        "GitHub comment edit predates its creation".into(),
                    ));
                }
                comments.push(Comment {
                    author: Actor {
                        id,
                        login: actor.login,
                    }
                    .identity()?,
                    body: data.body,
                    created_at,
                    edited_at,
                    reference: data.url,
                });
            }
        }
        Ok(comments)
    }

    fn reviews(&self, context: &AuthorizationContext) -> ProviderResult<Vec<Review>> {
        let base_path = repository_path(context)?;
        let reviews = self.api.rest_pages::<Vec<ReviewData>>(&format!(
            "{base_path}/pulls/{}/reviews?per_page=100",
            context.pr
        ))?;
        let mut out = Vec::new();
        for data in reviews.into_iter().flatten() {
            let state = match data.state.as_str() {
                "APPROVED" => ReviewState::Approved,
                "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
                "DISMISSED" => ReviewState::Dismissed,
                "PENDING" | "COMMENTED" => continue,
                _ => {
                    return Err(ProviderError::Technical(
                        "GitHub returned an unknown review state".into(),
                    ));
                }
            };
            let Some(author) = data.user else { continue };
            let submitted_at = data.submitted_at.as_deref().ok_or_else(|| {
                ProviderError::Technical(
                    "GitHub returned a review without a submission time".into(),
                )
            })?;
            let head_sha = data
                .commit_id
                .filter(|id| api::valid_sha(id))
                .ok_or_else(|| {
                    ProviderError::Technical(
                        "GitHub returned a review without a valid commit SHA".into(),
                    )
                })?;
            out.push(Review {
                author: author.identity()?,
                state,
                submitted_at: parse_timestamp(submitted_at)?,
                head_sha,
                reference: data.html_url,
            });
        }
        Ok(out)
    }

    fn eligible(
        &self,
        context: &AuthorizationContext,
        group: &ApproverGroup,
        identity: &Identity,
    ) -> ProviderResult<bool> {
        let id = identity
            .id
            .parse::<u64>()
            .map_err(|_| ProviderError::Technical("GitHub identity ID must be numeric".into()))?;
        match group {
            ApproverGroup::RepositoryWriters => {
                let base_path = repository_path(context)?;
                let login = api::login_path(&identity.login)?;
                let permission: Permission = self
                    .api
                    .rest(&format!("{base_path}/collaborators/{login}/permission"))
                    .map_err(|error| match error {
                        ProviderError::Inconclusive(detail) => ProviderError::Inconclusive(
                            format!("{detail}. Configure a GitHub token that can read this repository's collaborator roles (Metadata: read)"),
                        ),
                        error => error,
                    })?;
                Ok(permission.user.is_some_and(|user| user.id == id)
                    && matches!(
                        permission.permission.as_str(),
                        "admin" | "maintain" | "write"
                    ))
            }
            ApproverGroup::GithubUser(user) => {
                let mut cache = self.named_users.borrow_mut();
                let user_id = cache
                    .entry(user.clone())
                    .or_insert_with(|| self.lookup_user(user));
                user_id.clone().map(|user_id| user_id == Some(id))
            }
            ApproverGroup::GithubTeam(team) => {
                let mut cache = self.team_members.borrow_mut();
                let members = cache
                    .entry(team.clone())
                    .or_insert_with(|| self.lookup_team(team));
                members
                    .as_ref()
                    .map(|members| members.contains(&id))
                    .map_err(Clone::clone)
            }
        }
    }

    fn historical_evaluations(
        &self,
        context: &AuthorizationContext,
        head_sha: &str,
        before: u64,
    ) -> ProviderResult<Vec<HistoricalEvaluation>> {
        history::evaluations(&self.api, context, head_sha, before)
    }
}

impl GitHubProvider {
    fn lookup_user(&self, user: &str) -> ProviderResult<Option<u64>> {
        let user = api::login_path(user)?;
        self.api
            .rest_optional::<Actor>(&format!("users/{user}"))
            .map(|user| user.map(|user| user.id))
    }

    fn lookup_team(&self, team: &str) -> ProviderResult<BTreeSet<u64>> {
        let (org, team) = team.split_once('/').ok_or_else(|| {
            ProviderError::Technical("report has an invalid GitHub team slug".into())
        })?;
        check_part(org)?;
        check_part(team)?;
        let users = self
            .api
            .rest_pages::<Vec<Actor>>(&format!("orgs/{org}/teams/{team}/members?per_page=100"))?;
        Ok(users.into_iter().flatten().map(|user| user.id).collect())
    }
}

fn repository_path(context: &AuthorizationContext) -> ProviderResult<String> {
    let (owner, name) = repository_parts(&context.repository)?;
    Ok(format!("repos/{owner}/{name}"))
}

fn graphql_pull(response: &Value) -> ProviderResult<&Value> {
    response
        .pointer("/data/repository/pullRequest")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            ProviderError::Inconclusive("GitHub did not return the requested pull request".into())
        })
}
