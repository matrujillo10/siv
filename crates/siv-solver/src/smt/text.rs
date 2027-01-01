//! Exact QF_LIA representation of unary string tests with literal needles.
//!
//! String equality still compares integer IDs. Literal IDs have fixed answers.
//! Each fresh ID has one shared truth vector, never one per occurrence. Prefixes
//! must form a chain, as must suffixes. Every true component implies all its
//! matching shorter tests. These constraints suffice: concatenate the longest
//! prefix, every true substring and the longest suffix, separating even empty
//! endpoints with a scalar absent from the literals. No match crosses a gap.

use super::{MergedModel, SmtEncoder, StringPool, smt_or};
use crate::{Result, SolverError};
use siv_ir::ir::{CoreCmpOp, CoreLit, CoreTerm, previous_base};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(crate) struct TextDomain {
    pub patterns: BTreeSet<(CoreCmpOp, String)>,
    fields: BTreeMap<String, BTreeSet<String>>,
    slots: usize,
}

fn bit(id: i64, pattern: usize) -> String {
    format!("text_{id}_{pattern}")
}

impl TextDomain {
    pub fn collect(
        &mut self,
        op: CoreCmpOp,
        left: &CoreTerm,
        right: &CoreTerm,
        vars: &[(&str, &str)],
    ) {
        if op.is_text()
            && let CoreTerm::Literal(CoreLit::String(needle)) = right
            && let CoreTerm::Attr { var, field } | CoreTerm::PreviousAttr { var, field } = left
            && let Some((_, ty)) = vars.iter().rev().find(|(v, _)| *v == var)
        {
            self.fields
                .entry((*ty).to_owned())
                .or_default()
                .insert(field.clone());
            self.patterns.insert((op, needle.clone()));
        }
    }

    /// Different subsets of a root read one attribute. Unrelated types with
    /// the same field name still use the unrestricted pool, including aliases.
    pub(super) fn resolve_roots(&mut self, model: &MergedModel, scope: usize, sides: usize) {
        for (ty, fields) in std::mem::take(&mut self.fields) {
            let base = previous_base(&ty).unwrap_or(&ty);
            let root = model.env.root_entity.get(base).map_or(base, String::as_str);
            self.fields
                .entry(root.to_owned())
                .or_default()
                .extend(fields);
        }
        self.slots = self
            .fields
            .values()
            .map(BTreeSet::len)
            .sum::<usize>()
            .saturating_mul(scope)
            .saturating_mul(sides);
    }

    pub(super) fn test(
        &self,
        op: CoreCmpOp,
        left: &CoreTerm,
        right: &CoreTerm,
        value: &str,
    ) -> Result<String> {
        let CoreTerm::Literal(CoreLit::String(needle)) = right else {
            return Err(SolverError::Encoding(format!(
                "{op} requires a string literal"
            )));
        };
        if let CoreTerm::Literal(CoreLit::String(text)) = left {
            return Ok(op.matches_text(text, needle).to_string());
        }
        let p = self
            .patterns
            .iter()
            .position(|(kind, s)| *kind == op && s == needle)
            .ok_or_else(|| SolverError::Encoding(format!("missing text test for {op}")))?;
        Ok(format!("(text_match_{p} {value})"))
    }

    fn fresh(&self, pool: &StringPool) -> std::ops::Range<i64> {
        let first = pool.n_literals() as i64;
        first
            ..pool
                .n_literals()
                .saturating_add(self.slots)
                .min(i64::MAX as usize) as i64
    }

    pub(super) fn declare(&self, pool: &StringPool, out: &mut String) -> Result<()> {
        if self.patterns.is_empty() {
            return Ok(());
        }
        // Reject the degenerate full alphabet before making any solver claim.
        pool.separator()?;
        let mut required = Vec::new();
        for (i, (op, s)) in self.patterns.iter().enumerate() {
            for (j, (other, t)) in self.patterns.iter().enumerate() {
                if i == j || t.is_empty() {
                    continue;
                }
                if (*other == CoreCmpOp::Contains || op == other) && other.matches_text(s, t) {
                    required.push((i, j, true));
                } else if i < j
                    && op == other
                    && *op != CoreCmpOp::Contains
                    && !op.matches_text(t, s)
                {
                    required.push((i, j, false));
                }
            }
        }
        for id in self.fresh(pool) {
            for (i, (_, s)) in self.patterns.iter().enumerate() {
                let name = bit(id, i);
                out.push_str(&format!("(declare-const {name} Bool)\n"));
                if s.is_empty() {
                    out.push_str(&format!("(assert {name})\n"));
                }
            }
            for &(i, j, positive) in &required {
                let a = bit(id, i);
                let b = bit(id, j);
                let consequence = if positive { b } else { format!("(not {b})") };
                out.push_str(&format!("(assert (=> {a} {consequence}))\n"));
            }
        }
        for (i, (op, s)) in self.patterns.iter().enumerate() {
            let mut choices: Vec<_> = pool
                .ids
                .iter()
                .filter(|(v, _)| op.matches_text(v, s))
                .map(|(_, id)| format!("(= x {id})"))
                .collect();
            choices.extend(
                self.fresh(pool)
                    .map(|id| format!("(and (= x {id}) {})", bit(id, i))),
            );
            out.push_str(&format!(
                "(define-fun text_match_{i} ((x Int)) Bool {})\n",
                smt_or(&choices)
            ));
        }
        Ok(())
    }
}

impl StringPool {
    fn separator(&self) -> Result<char> {
        // Also keep the fallback str_<id> alphabet disjoint.
        let used: BTreeSet<_> = self
            .ids
            .keys()
            .flat_map(|s| s.chars())
            .chain("str_0123456789".chars())
            .collect();
        ('!'..=char::MAX)
            .chain('\0'..=' ')
            .find(|ch| !used.contains(ch))
            .ok_or_else(|| SolverError::Encoding("no unused scalar for string witnesses".into()))
    }
}

impl SmtEncoder<'_> {
    pub(super) fn string_domain(&self, root: &str, field: &str) -> i64 {
        if self
            .text
            .fields
            .get(root)
            .is_some_and(|fs| fs.contains(field))
        {
            self.text.fresh(&self.strings).end
        } else {
            self.strings.domain_size(self.scope)
        }
    }

    /// Only observe the signature of fresh IDs that appear in live, present fields.
    pub(crate) fn text_symbols(&self, used: &BTreeSet<i64>) -> Vec<String> {
        self.text
            .fresh(&self.strings)
            .filter(|id| used.contains(id))
            .flat_map(|id| (0..self.text.patterns.len()).map(move |i| bit(id, i)))
            .collect()
    }

    /// Decode a witnessed attribute using the canonical root entity name
    /// (the same on either snapshot). Missing or impossible bits are errors.
    pub fn decode_string(
        &self,
        root: &str,
        field: &str,
        code: i64,
        assignments: &BTreeMap<String, String>,
    ) -> Result<String> {
        if !(0..self.string_domain(root, field)).contains(&code) {
            return Err(SolverError::Encoding(format!(
                "string ID {code} outside the domain of field {root}.{field}"
            )));
        }
        let fresh = self.text.fresh(&self.strings);
        if !fresh.contains(&code) {
            return Ok(self.strings.decode(code));
        }
        let mut prefix = "";
        let mut suffix = "";
        let mut middle = Vec::new();
        for (i, (op, needle)) in self.text.patterns.iter().enumerate() {
            let key = bit(code, i);
            match assignments.get(&key).map(String::as_str) {
                Some("false") => continue,
                Some("true") => {}
                _ => {
                    return Err(SolverError::Encoding(format!(
                        "invalid or missing truth value for {key}"
                    )));
                }
            }
            match op {
                CoreCmpOp::StartsWith if needle.len() > prefix.len() => prefix = needle,
                CoreCmpOp::EndsWith if needle.len() > suffix.len() => suffix = needle,
                CoreCmpOp::Contains => middle.push(needle),
                _ => {}
            }
        }
        let gap = self.strings.separator()?;
        // Vary the length of the first gap to distinguish different fresh IDs
        // with the same truth vector. Always pad both ends, even with no match.
        let mut value = prefix.to_owned();
        value.extend(std::iter::repeat_n(gap, (code - fresh.start) as usize + 1));
        for needle in middle {
            value.push_str(needle);
            value.push(gap);
        }
        value.push_str(suffix);
        for (i, (op, needle)) in self.text.patterns.iter().enumerate() {
            if op.matches_text(&value, needle) != (assignments[&bit(code, i)] == "true") {
                return Err(SolverError::Encoding(format!(
                    "inconsistent text signature for string ID {code}"
                )));
            }
        }
        Ok(value)
    }
}
