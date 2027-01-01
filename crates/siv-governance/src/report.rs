use crate::policy::Decision;
use crate::requests::Request;
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use siv_ir::verdict::ExitCode;
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionContext {
    pub repository: Option<String>,
    pub pr: Option<u64>,
    pub base_sha: String,
    pub head_sha: String,
    pub merge_sha: Option<String>,
}

/// Application checks selected for the candidate run, separate from governance policy.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ValidationOptions {
    pub l1: bool,
    pub allow_stale: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationReport {
    pub schema_version: u32,
    pub context: RevisionContext,
    pub evaluated_at: Option<String>,
    pub complete: bool,
    pub validation_options: ValidationOptions,
    /// Application verdict from the candidate execution used for comparison.
    /// Absent when that execution could not produce a verdict.
    pub validation_exit_code: Option<ExitCode>,
    pub affected: Vec<Value>,
    pub diagnostics: Vec<String>,
    pub requests: Vec<Request>,
}

impl EvaluationReport {
    pub fn new(context: RevisionContext) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            context,
            evaluated_at: utc_now(),
            complete: true,
            validation_options: ValidationOptions::default(),
            validation_exit_code: None,
            affected: Vec::new(),
            diagnostics: Vec::new(),
            requests: Vec::new(),
        }
    }

    /// Even a complete comparison cannot support votes without conclusive validation.
    /// A known application failure separately denies the merge.
    pub(crate) fn supports_votes(&self) -> bool {
        self.complete
            && self.validation_options.l1
            && matches!(
                self.validation_exit_code,
                Some(ExitCode::Pass | ExitCode::Fail)
            )
    }

    /// Validate the wire contract independently of live context and provider access.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(format!(
                "unsupported governance report schema {}",
                self.schema_version
            ));
        }

        let mut scopes = BTreeSet::new();
        for request in &self.requests {
            if !scopes.insert(&request.scope) {
                return Err(format!(
                    "duplicate governance request scope for {}",
                    request.id
                ));
            }
            request.validate(&self.context)?;
            if request.policy.decision == Decision::RequireApproval
                && request.policy.requirements.is_empty()
            {
                return Err(format!(
                    "{} requires approval but has no quorum",
                    request.id
                ));
            }
        }
        Ok(())
    }
}

fn utc_now() -> Option<String> {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let mut days = seconds / 86_400;
    let mut year = 1970;
    let leap_year = |year: u64| {
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
    };
    while days >= if leap_year(year) { 366 } else { 365 } {
        days -= if leap_year(year) { 366 } else { 365 };
        year += 1;
    }
    let months = [
        31,
        if leap_year(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut month = 1;
    for length in months {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    let day = days + 1;
    let hour = seconds / 3_600 % 24;
    let minute = seconds / 60 % 60;
    let second = seconds % 60;
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}
