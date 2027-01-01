//! A completed run keeps the Guarantee Report fields at the top level.
//! An aborted run carries diagnostics instead of fabricated verdicts.
use serde::Serialize;
use siv_ir::verdict::{ExitCode, GuaranteeReport, REPORT_SCHEMA_VERSION};

#[derive(Serialize)]
pub struct Build {
    version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<&'static str>,
}

const BUILD: Build = Build {
    version: env!("CARGO_PKG_VERSION"),
    revision: option_env!("SIV_BUILD_REVISION"),
};

#[derive(Serialize)]
struct Completed<'a> {
    status: &'static str,
    build: Build,
    #[serde(flatten)]
    report: &'a GuaranteeReport,
}

pub fn completed(report: &GuaranteeReport) -> impl Serialize + '_ {
    Completed {
        status: "completed",
        build: BUILD,
        report,
    }
}

pub fn aborted(
    code: ExitCode,
    phase: &str,
    extractor: Option<&str>,
    message: &str,
) -> serde_json::Value {
    serde_json::json!({
        "schema_version": REPORT_SCHEMA_VERSION,
        "status": "aborted",
        "build": BUILD,
        "phase": phase,
        "exit_code": code,
        "message": message,
        "diagnostics": [{"extractor": extractor, "message": message}],
    })
}
