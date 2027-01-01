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

pub(crate) const BUILD: Build = Build {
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
    diagnostics: &[siv_runner::ExtractorDiagnostic],
    message: &str,
) -> serde_json::Value {
    let diagnostics = if diagnostics.is_empty() {
        serde_json::json!([{"extractor": null, "message": message}])
    } else {
        serde_json::json!(diagnostics)
    };
    serde_json::json!({
        "schema_version": REPORT_SCHEMA_VERSION,
        "status": "aborted",
        "build": BUILD,
        "phase": phase,
        "exit_code": code,
        "message": message,
        "diagnostics": diagnostics,
    })
}
