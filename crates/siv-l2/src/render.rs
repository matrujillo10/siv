//! Human-readable rendering of lowered rules and synthesized worlds, used when the certifier
//! has to show *why* two semantics disagree (SMT vs. SQL, see `certifier.rs`).
//!
//! Formulas use the canonical `Display` of `siv_ir::ir::CoreFormula` (see `siv_ir::pretty`),
//! the same text the golden tests pin, so a mismatch report reads exactly like `.core.txt`.

use siv_ir::fact::FactRecord;
use siv_solver::merger::MergedRule;

/// Renders a merged rule: name, `for` domain, `when` guard and the full lowered formula.
pub fn render_rule(rule: &MergedRule) -> String {
    let mut out = format!("rule {}\n", rule.name);
    if !rule.for_vars.is_empty() {
        let vars: Vec<String> = rule
            .for_vars
            .iter()
            .map(|(v, t)| format!("{v}: {t}"))
            .collect();
        out.push_str(&format!("  for {}\n", vars.join(", ")));
    }
    if let Some(g) = &rule.when_guard {
        out.push_str(&format!("  when {g}\n"));
    }
    out.push_str(&format!("  formula {}", rule.formula));
    out
}

/// Renders a world as one compact JSON object per line (the Fact IR wire format).
pub fn render_facts(facts: &[FactRecord]) -> String {
    facts
        .iter()
        .map(|f| serde_json::to_string(f).unwrap_or_else(|_| format!("{f:?}")))
        .collect::<Vec<_>>()
        .join("\n")
}
