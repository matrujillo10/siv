use serde::de::DeserializeOwned;
use serde_json::Value;
use siv_governance::authorization::{AuthorizationContext, ProviderError, ProviderResult};
use siv_process::{AddressSpaceLimit, EnvPolicy, SubprocessOutput, SubprocessSpec, run_subprocess};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct Api;

const GH_TIMEOUT: Duration = Duration::from_secs(45);
pub(crate) const MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;

impl Api {
    pub(crate) fn rest<T: DeserializeOwned>(&self, path: &str) -> ProviderResult<T> {
        self.rest_optional(path)?.ok_or_else(|| {
            ProviderError::Inconclusive(format!(
                "GitHub resource is unavailable ({})",
                endpoint(path)
            ))
        })
    }

    pub(crate) fn rest_optional<T: DeserializeOwned>(
        &self,
        path: &str,
    ) -> ProviderResult<Option<T>> {
        let label = endpoint(path);
        let result = self.run(["api", "--hostname", "github.com", path], label)?;
        if !result.success() && http_status(&result.stderr) == Some(404) {
            return Ok(None);
        }
        check(&result, label)?;
        json(&result.stdout, label).map(Some)
    }

    pub(crate) fn rest_pages<T: DeserializeOwned>(&self, path: &str) -> ProviderResult<Vec<T>> {
        let label = endpoint(path);
        let result = self.run(
            [
                "api",
                "--hostname",
                "github.com",
                "--paginate",
                "--slurp",
                path,
            ],
            label,
        )?;
        check(&result, label)?;
        let pages: Vec<T> = json(&result.stdout, label)?;
        if pages.is_empty() {
            return Err(ProviderError::Technical(format!(
                "GitHub returned no pages for {label}"
            )));
        }
        Ok(pages)
    }

    pub(crate) fn graphql(
        &self,
        context: &AuthorizationContext,
        query: &str,
        paginated: bool,
    ) -> ProviderResult<Vec<Value>> {
        let (owner, repo) = repository_parts(&context.repository)?;
        let pr = i32::try_from(context.pr).map_err(|_| {
            ProviderError::Inconclusive("pull request number is out of GitHub range".into())
        })?;
        let mut args = vec![
            "api".to_owned(),
            "--hostname".to_owned(),
            "github.com".to_owned(),
            "graphql".to_owned(),
            "-f".to_owned(),
            format!("query={query}"),
            "-f".to_owned(),
            format!("owner={owner}"),
            "-f".to_owned(),
            format!("repo={repo}"),
            "-F".to_owned(),
            format!("pr={pr}"),
        ];
        if paginated {
            args.push("--paginate".into());
            args.push("--slurp".into());
        }
        let label = "pull request GraphQL";
        let result = self.run(args, label)?;
        let raw: Value = match serde_json::from_slice(&result.stdout) {
            Ok(raw) => raw,
            Err(_) => {
                check(&result, label)?;
                return Err(ProviderError::Technical(
                    "GitHub returned invalid GraphQL JSON".into(),
                ));
            }
        };
        let pages = if paginated {
            match raw {
                Value::Array(pages) => pages,
                other => vec![other],
            }
        } else {
            vec![raw]
        };
        for page in &pages {
            if let Some(errors) = page
                .get("errors")
                .and_then(Value::as_array)
                .filter(|errors| !errors.is_empty())
            {
                let access_error = errors.iter().all(|error| {
                    matches!(
                        error
                            .get("type")
                            .and_then(Value::as_str)
                            .or_else(|| error.pointer("/extensions/type").and_then(Value::as_str)),
                        Some("FORBIDDEN" | "UNAUTHORIZED" | "NOT_FOUND" | "RATE_LIMITED")
                    )
                });
                return Err(if access_error {
                    ProviderError::Inconclusive("GitHub GraphQL evidence is inaccessible".into())
                } else {
                    ProviderError::Technical("GitHub returned a GraphQL error".into())
                });
            }
        }
        check(&result, label)?;
        if pages.is_empty() {
            return Err(ProviderError::Technical(
                "GitHub returned no GraphQL pages".into(),
            ));
        }
        Ok(pages)
    }

    pub(crate) fn run<I, S>(&self, args: I, operation: &str) -> ProviderResult<SubprocessOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        run_subprocess(
            &SubprocessSpec::new("gh", args)
                .env(
                    EnvPolicy::default()
                        .pass([
                            "GH_TOKEN",
                            "GITHUB_TOKEN",
                            "GH_CONFIG_DIR",
                            "HTTPS_PROXY",
                            "NO_PROXY",
                            "SSL_CERT_FILE",
                        ])
                        .set("GH_HOST", "github.com")
                        .set("GH_PROMPT_DISABLED", "1"),
                )
                .timeout(GH_TIMEOUT)
                .address_space_limit(AddressSpaceLimit::Unlimited),
        )
        .map_err(|error| {
            ProviderError::Technical(format!("could not run GitHub CLI for {operation}: {error}"))
        })
    }
}

fn endpoint(path: &str) -> &str {
    path.split('?').next().unwrap_or(path)
}

pub(crate) fn check(result: &SubprocessOutput, operation: &str) -> ProviderResult<()> {
    if result.success() {
        return Ok(());
    }
    let status = http_status(&result.stderr);
    if matches!(status, Some(401 | 403 | 404 | 410 | 429))
        || result.stderr.contains("gh auth login")
        || result
            .stderr
            .contains("set the GH_TOKEN environment variable")
    {
        return Err(ProviderError::Inconclusive(format!(
            "GitHub evidence is inaccessible ({operation})"
        )));
    }
    let details = status.map_or_else(
        || result.failure_summary(),
        |status| format!("HTTP {status}"),
    );
    Err(ProviderError::Technical(format!(
        "GitHub request failed for {operation}: {details}"
    )))
}

pub(crate) fn http_status(stderr: &str) -> Option<u16> {
    let (_, number) = stderr.rsplit_once("HTTP ")?;
    let prefix = number.get(..3)?;
    prefix.parse().ok()
}

pub(crate) fn json<T: DeserializeOwned>(data: &[u8], operation: &str) -> ProviderResult<T> {
    serde_json::from_slice(data).map_err(|error| {
        ProviderError::Technical(format!("invalid GitHub JSON for {operation}: {error}"))
    })
}

pub(crate) fn decode<T: DeserializeOwned>(data: Value, operation: &str) -> ProviderResult<T> {
    serde_json::from_value(data).map_err(|error| {
        ProviderError::Technical(format!("invalid GitHub JSON for {operation}: {error}"))
    })
}

pub(crate) fn repository_parts(repository: &str) -> ProviderResult<(&str, &str)> {
    let invalid =
        || ProviderError::Inconclusive("GitHub repository must be an owner/name pair".into());
    let (owner, name) = repository.split_once('/').ok_or_else(invalid)?;
    check_part(owner).map_err(|_| invalid())?;
    check_part(name).map_err(|_| invalid())?;
    Ok((owner, name))
}

pub(crate) fn check_part(value: &str) -> ProviderResult<()> {
    if value.is_empty()
        || matches!(value, "." | "..")
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(ProviderError::Technical(
            "invalid GitHub API path component".into(),
        ));
    }
    Ok(())
}

pub(crate) fn login_path(value: &str) -> ProviderResult<String> {
    if let Some(bot) = value.strip_suffix("[bot]") {
        check_part(bot)?;
        return Ok(format!("{bot}%5Bbot%5D"));
    }
    check_part(value)?;
    Ok(value.to_owned())
}

pub(crate) fn valid_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn parse_timestamp(value: &str) -> ProviderResult<u64> {
    parse_utc(value)
        .ok_or_else(|| ProviderError::Technical("GitHub returned an invalid UTC timestamp".into()))
}

fn parse_utc(value: &str) -> Option<u64> {
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || bytes.get(10) != Some(&b'T')
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
        || bytes.last() != Some(&b'Z')
    {
        return None;
    }
    if bytes.len() > 20
        && (bytes[19] != b'.'
            || bytes.len() < 22
            || !bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit))
    {
        return None;
    }
    let number = |start, end| -> Option<u64> {
        let field = value.get(start..end)?;
        field
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| field.parse().ok())
            .flatten()
    };
    let year = number(0, 4)?;
    let month = number(5, 7)?;
    let day = number(8, 10)?;
    let hour = number(11, 13)?;
    let minute = number(14, 16)?;
    let second = number(17, 19)?;
    if year < 1970 || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let leap = |year: u64| {
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
    };
    let months = [
        31,
        if leap(year) { 29 } else { 28 },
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
    let index = (month - 1) as usize;
    if day == 0 || day > months[index] {
        return None;
    }
    let previous_year = year - 1;
    let leap_days = previous_year / 4 - previous_year / 100 + previous_year / 400;
    let leap_days_before_epoch = 1969 / 4 - 1969 / 100 + 1969 / 400;
    let days = (year - 1970) * 365 + leap_days - leap_days_before_epoch
        + months[..index].iter().sum::<u64>()
        + day
        - 1;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;
    use siv_process::ExitOutcome;

    fn failed_run(stderr: &str) -> SubprocessOutput {
        SubprocessOutput {
            exit: ExitOutcome::Code(1),
            timed_out: false,
            output_limit_exceeded: false,
            stdout: Vec::new(),
            stdout_total_bytes: 0,
            stderr: stderr.into(),
            stderr_truncated: false,
            elapsed: Duration::ZERO,
            address_space_limit: None,
            pipes_abandoned: false,
        }
    }

    #[test]
    fn maps_access_failures_and_distinguishes_transport_and_corrupt_data() {
        for status in [401, 403, 404, 429] {
            let output = failed_run(&format!("gh: unavailable (HTTP {status})"));
            assert!(matches!(
                check(&output, "reviews"),
                Err(ProviderError::Inconclusive(_))
            ));
        }
        for stderr in [
            "gh: unavailable (HTTP 503)",
            "failed to connect to api.github.com",
        ] {
            assert!(matches!(
                check(&failed_run(stderr), "reviews"),
                Err(ProviderError::Technical(_))
            ));
        }
        assert!(matches!(
            json::<Value>(b"invalid response", "reviews"),
            Err(ProviderError::Technical(_))
        ));
    }

    #[test]
    fn normalizes_provider_timestamps_for_strict_event_ordering() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(parse_timestamp("1970-01-01T00:00:01.981Z").unwrap(), 1);
        assert_eq!(
            parse_timestamp("2024-03-01T00:00:00Z").unwrap()
                - parse_timestamp("2024-02-28T00:00:00Z").unwrap(),
            2 * 86_400
        );
        assert!(parse_timestamp("2025-02-29T00:00:00Z").is_err());
        assert!(parse_timestamp("2025-01-01T00:00:00.Z").is_err());
        assert!(parse_timestamp("2025-01-01T00:00:00+00:00").is_err());
    }

    #[test]
    fn validates_route_components_before_invoking_gh() {
        assert_eq!(repository_parts("acme/my.app").unwrap(), ("acme", "my.app"));
        for route in ["-R", "org/../app", "org/app?x", "org/.."] {
            assert!(repository_parts(route).is_err());
        }
        assert_eq!(
            login_path("governance[bot]").unwrap(),
            "governance%5Bbot%5D"
        );
    }
}
