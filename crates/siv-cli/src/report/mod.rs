//! Renderers of the Guarantee Report (`siv run`): human text (ADR-011) and SARIF 2.1.0.
//! JSON is the serialized `siv_ir::verdict::GuaranteeReport` itself.

pub mod human;
pub mod sarif;
