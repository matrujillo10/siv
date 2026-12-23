use siv_ir::Span;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

/// Records the first declaration of `name` in a per-kind name table.
///
/// Returns `None` for a first declaration and `Some(first_span)` for a repeat, so callers can
/// report the repeat at its own span while pointing back at the original.
pub(super) fn declare_once(
    seen: &mut HashMap<String, Span>,
    name: &str,
    span: &Span,
) -> Option<Span> {
    match seen.entry(name.to_string()) {
        Entry::Occupied(prev) => Some(prev.get().clone()),
        Entry::Vacant(slot) => {
            slot.insert(span.clone());
            None
        }
    }
}
