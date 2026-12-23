//! Kubernetes label selectors (`matchLabels` + `matchExpressions`), evaluated like the API
//! server does: every requirement must hold, an empty selector matches every object.

use crate::read::Reader;
use crate::yaml::Node;
use siv_extractor_sdk::ExtractionError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    In,
    NotIn,
    Exists,
    DoesNotExist,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    pub key: String,
    pub op: Op,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selector {
    pub requirements: Vec<Requirement>,
}

impl Selector {
    /// `matchLabels: {k: v}` entries are `k In (v)`.
    pub fn from_pairs(pairs: &[(String, String, usize)]) -> Selector {
        Selector {
            requirements: pairs
                .iter()
                .map(|(k, v, _)| Requirement {
                    key: k.clone(),
                    op: Op::In,
                    values: vec![v.clone()],
                })
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.requirements.is_empty()
    }

    /// Whether an object with exactly `labels` is selected.
    pub fn matches(&self, labels: &[(String, String)]) -> bool {
        let get = |k: &str| {
            labels
                .iter()
                .find(|(lk, _)| lk == k)
                .map(|(_, v)| v.as_str())
        };
        self.requirements.iter().all(|r| match r.op {
            Op::In => get(&r.key).is_some_and(|v| r.values.iter().any(|x| x == v)),
            Op::NotIn => get(&r.key).is_none_or(|v| !r.values.iter().any(|x| x == v)),
            Op::Exists => get(&r.key).is_some(),
            Op::DoesNotExist => get(&r.key).is_none(),
        })
    }

    /// Parses a `LabelSelector` mapping (`matchLabels`, `matchExpressions`).
    pub fn parse(reader: &Reader, node: &Node, what: &str) -> Result<Selector, ExtractionError> {
        let mut sel = match reader.opt_map(node, "matchLabels", &format!("{what}.matchLabels"))? {
            Some(m) => {
                Selector::from_pairs(&reader.string_pairs(m, &format!("{what}.matchLabels"))?)
            }
            None => Selector::default(),
        };
        for (i, expr) in reader
            .opt_seq(
                node,
                "matchExpressions",
                &format!("{what}.matchExpressions"),
            )?
            .iter()
            .enumerate()
        {
            let at = format!("{what}.matchExpressions[{i}]");
            let key = reader
                .opt_str(expr, "key", &format!("{at}.key"))?
                .ok_or_else(|| reader.err(expr.line, format!("{at}.key is required")))?;
            let op = match reader
                .opt_str(expr, "operator", &format!("{at}.operator"))?
                .ok_or_else(|| reader.err(expr.line, format!("{at}.operator is required")))?
                .as_str()
            {
                "In" => Op::In,
                "NotIn" => Op::NotIn,
                "Exists" => Op::Exists,
                "DoesNotExist" => Op::DoesNotExist,
                other => {
                    return Err(reader.err(
                        expr.line,
                        format!(
                            "{at}.operator {other:?} is not one of In, NotIn, Exists, DoesNotExist"
                        ),
                    ));
                }
            };
            let values = reader.strings(
                reader.opt_seq(expr, "values", &format!("{at}.values"))?,
                &format!("{at}.values[]"),
            )?;
            let needs_values = matches!(op, Op::In | Op::NotIn);
            if needs_values == values.is_empty() {
                return Err(reader.err(
                    expr.line,
                    format!(
                        "{at}: operator {} {} `values`",
                        match op {
                            Op::In => "In",
                            Op::NotIn => "NotIn",
                            Op::Exists => "Exists",
                            Op::DoesNotExist => "DoesNotExist",
                        },
                        if needs_values {
                            "needs"
                        } else {
                            "must not have"
                        }
                    ),
                ));
            }
            sel.requirements.push(Requirement { key, op, values });
        }
        Ok(sel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::parse_documents;

    fn labels(p: &[(&str, &str)]) -> Vec<(String, String)> {
        p.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn sel(src: &str) -> Result<Selector, ExtractionError> {
        let docs = parse_documents(src).unwrap();
        Selector::parse(&Reader::new("t.yaml"), &docs[0], "selector")
    }

    #[test]
    fn match_labels_and_expressions() {
        let s = sel("matchLabels: {app: web}\nmatchExpressions:\n  - {key: tier, operator: In, values: [fe, be]}\n  - {key: canary, operator: DoesNotExist}\n").unwrap();
        assert!(s.matches(&labels(&[("app", "web"), ("tier", "fe")])));
        assert!(!s.matches(&labels(&[("app", "web"), ("tier", "db")])));
        assert!(!s.matches(&labels(&[("app", "web"), ("tier", "fe"), ("canary", "1")])));
        assert!(
            !s.matches(&labels(&[("tier", "fe")])),
            "matchLabels key missing"
        );
        let s = sel("matchExpressions:\n  - {key: env, operator: NotIn, values: [dev]}\n  - {key: app, operator: Exists}\n").unwrap();
        assert!(
            s.matches(&labels(&[("app", "x")])),
            "NotIn matches an absent key"
        );
        assert!(!s.matches(&labels(&[("app", "x"), ("env", "dev")])));
    }

    #[test]
    fn empty_selector_matches_everything() {
        let s = sel("{}\n").unwrap();
        assert!(s.is_empty() && s.matches(&[]) && s.matches(&labels(&[("a", "b")])));
    }

    #[test]
    fn invalid_selectors_are_errors() {
        for (src, msg) in [
            (
                "matchExpressions:\n  - {key: a, operator: Maybe}\n",
                "is not one of",
            ),
            (
                "matchExpressions:\n  - {key: a, operator: In}\n",
                "needs `values`",
            ),
            (
                "matchExpressions:\n  - {key: a, operator: Exists, values: [x]}\n",
                "must not have",
            ),
            ("matchLabels: {a: 1}\n", "must be a string"),
            ("matchLabels: [a]\n", "must be a mapping"),
        ] {
            let e = sel(src).unwrap_err();
            assert!(e.message.contains(msg), "{src}: {}", e.message);
            assert!(e.line.is_some());
        }
    }
}
