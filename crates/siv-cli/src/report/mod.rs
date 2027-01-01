//! Renderers of the Guarantee Report (`siv run`): human text (ADR-011) and SARIF 2.1.0.
//! JSON includes the build and distinguishes aborted runs from completed reports.

pub mod human;
pub mod json;
pub mod sarif;
