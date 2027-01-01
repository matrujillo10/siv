//! Renderers of the Guarantee Report (`siv run`): human text (ADR-011) and SARIF 2.1.0.
//! JSON includes the build and distinguishes aborted runs from completed reports.

pub mod human;
pub mod json;
pub mod sarif;

/// Human and SARIF messages share the opt-in witness display. Keep the
/// ordinary message and the structured JSON finding independent.
fn finding_message(f: &siv_ir::verdict::Finding) -> std::borrow::Cow<'_, str> {
    use siv_ir::verdict::{QuantifierEvidence, QuantifierKind};
    use std::fmt::Write;
    // One budget for the whole finding, including siblings and nested matches.
    // A separate maximum at each level would still permit exponential output.
    const MAX_DISPLAYED_MATCHES: usize = 12;
    fn append(text: &mut String, evidence: &[QuantifierEvidence], depth: usize, left: &mut usize) {
        for q in evidence {
            let label = match q.quantifier {
                QuantifierKind::Exists => "witnesses",
                QuantifierKind::Forall => "counterexamples",
            };
            let indent = "  ".repeat(depth);
            let _ = write!(
                text,
                "\n{indent}{label} for {} ({}): {}",
                q.variable,
                q.entity_type,
                q.matches.len()
            );
            for (shown, m) in q.matches.iter().enumerate() {
                if *left == 0 {
                    let _ = write!(
                        text,
                        "\n{indent}  … and {} more (see --format json)",
                        q.matches.len() - shown
                    );
                    break;
                }
                *left -= 1;
                let _ = write!(text, "\n{indent}  {:?}", m.entity_id);
                for (field, value) in &m.values {
                    let _ = write!(text, " {field}={value}");
                }
                append(text, &m.nested, depth + 2, left);
            }
        }
    }
    if f.evidence.quantifiers.is_empty() && f.evidence.incomplete.is_none() {
        return (&f.message).into();
    }
    let mut text = f.message.clone();
    let mut budget = MAX_DISPLAYED_MATCHES;
    append(&mut text, &f.evidence.quantifiers, 3, &mut budget);
    if let Some(error) = &f.evidence.incomplete {
        let _ = write!(text, "\n      incomplete evidence: {error}");
    }
    text.into()
}
