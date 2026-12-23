//! YAML loading: `saphyr` (YAML 1.2, pure Rust) into a small owned tree that keeps the line of
//! every node and every mapping key.
//!
//! Policy decisions made here, all fail-closed:
//! - a YAML syntax error (including a duplicate mapping key) is an error naming the line;
//! - a mapping key that is not a scalar is an error (this is how an unquoted Helm action such as
//!   `name: {{ .Release.Name }}` shows up: YAML reads it as a flow mapping with a mapping key);
//! - a node with a custom tag (`!Ref`, `!vault ...`) is an error: its meaning is not YAML's;
//! - merge keys (`<<: *anchor`, YAML 1.1, accepted by `kubectl`) are expanded, explicit keys win
//!   over merged ones and earlier merged mappings win over later ones;
//! - an alias is expanded by the parser, bounded by its own node budget against alias bombs.

use saphyr::{LoadableYamlNode, MarkedYamlOwned, ScalarOwned, YamlDataOwned};

/// A parsed node. `line` is 1-based and absolute within the file.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub line: usize,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq(Vec<Node>),
    Map(Vec<Entry>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub key: String,
    pub key_line: usize,
    pub value: Node,
}

/// A YAML problem, to be reported as `<file>:<line>: <message>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlError {
    pub line: Option<usize>,
    pub message: String,
}

const MAX_DEPTH: usize = 128;

impl Node {
    /// `true` for a YAML `null` (an empty value counts).
    pub fn is_null(&self) -> bool {
        matches!(self.value, Value::Null)
    }

    /// The value of `key` when this node is a mapping that has it.
    pub fn get(&self, key: &str) -> Option<&Node> {
        match &self.value {
            Value::Map(entries) => entries.iter().find(|e| e.key == key).map(|e| &e.value),
            _ => None,
        }
    }

    /// The entry of `key` (value and key line) when this node is a mapping that has it.
    pub fn entry(&self, key: &str) -> Option<&Entry> {
        match &self.value {
            Value::Map(entries) => entries.iter().find(|e| e.key == key),
            _ => None,
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self.value {
            Value::Null => "null",
            Value::Bool(_) => "a boolean",
            Value::Int(_) => "an integer",
            Value::Float(_) => "a number",
            Value::Str(_) => "a string",
            Value::Seq(_) => "a sequence",
            Value::Map(_) => "a mapping",
        }
    }
}

/// Parses every document of `text` (`---` separated). An empty document is a `Null` node.
pub fn parse_documents(text: &str) -> Result<Vec<Node>, YamlError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let docs = MarkedYamlOwned::load_from_str(text).map_err(|e| YamlError {
        line: Some(e.marker().line()),
        message: format!("invalid YAML: {}", e.info()),
    })?;
    docs.iter().map(|d| convert(d, 0)).collect()
}

fn line_of(n: &MarkedYamlOwned) -> usize {
    n.span.start.line()
}

fn convert(n: &MarkedYamlOwned, depth: usize) -> Result<Node, YamlError> {
    let line = line_of(n);
    if depth > MAX_DEPTH {
        return Err(YamlError {
            line: Some(line),
            message: format!("YAML nested deeper than {MAX_DEPTH} levels"),
        });
    }
    let value = match &n.data {
        YamlDataOwned::Value(s) => match s {
            ScalarOwned::Null => Value::Null,
            ScalarOwned::Boolean(b) => Value::Bool(*b),
            ScalarOwned::Integer(i) => Value::Int(*i),
            ScalarOwned::FloatingPoint(f) => Value::Float(f.0),
            ScalarOwned::String(s) => Value::Str(s.clone()),
        },
        YamlDataOwned::Representation(s, _, _) => Value::Str(s.clone()),
        YamlDataOwned::Sequence(items) => Value::Seq(
            items
                .iter()
                .map(|i| convert(i, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        YamlDataOwned::Mapping(map) => convert_mapping(map.iter(), depth)?,
        YamlDataOwned::Tagged(tag, _) => {
            return Err(YamlError {
                line: Some(line),
                message: format!(
                    "unsupported YAML tag `{}{}`: custom tags have no Kubernetes meaning",
                    tag.handle, tag.suffix
                ),
            });
        }
        YamlDataOwned::Alias(_) | YamlDataOwned::BadValue => {
            return Err(YamlError {
                line: Some(line),
                message: "unresolvable YAML value (unknown alias or invalid scalar)".to_string(),
            });
        }
    };
    Ok(Node { line, value })
}

fn convert_mapping<'a>(
    pairs: impl Iterator<Item = (&'a MarkedYamlOwned, &'a MarkedYamlOwned)>,
    depth: usize,
) -> Result<Value, YamlError> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut merges: Vec<Node> = Vec::new();
    for (k, v) in pairs {
        let key_line = line_of(k);
        let key = match &k.data {
            YamlDataOwned::Value(ScalarOwned::String(s)) => s.clone(),
            YamlDataOwned::Value(ScalarOwned::Integer(i)) => i.to_string(),
            YamlDataOwned::Value(ScalarOwned::Boolean(b)) => b.to_string(),
            YamlDataOwned::Value(ScalarOwned::FloatingPoint(f)) => f.0.to_string(),
            YamlDataOwned::Value(ScalarOwned::Null) => "null".to_string(),
            YamlDataOwned::Representation(s, _, _) => s.clone(),
            _ => {
                return Err(YamlError {
                    line: Some(key_line),
                    message: "a mapping key is not a scalar (an unquoted template action such \
                              as `{{ ... }}` reads as a YAML mapping)"
                        .to_string(),
                });
            }
        };
        let value = convert(v, depth + 1)?;
        if key == "<<" {
            merges.push(value);
        } else {
            entries.push(Entry {
                key,
                key_line,
                value,
            });
        }
    }
    for merge in merges {
        let sources = match merge.value {
            Value::Map(_) => vec![merge],
            Value::Seq(items) => items,
            _ => {
                return Err(YamlError {
                    line: Some(merge.line),
                    message: format!(
                        "merge key `<<` needs a mapping or a sequence of mappings, got {}",
                        merge.kind_name()
                    ),
                });
            }
        };
        for source in sources {
            let Value::Map(source_entries) = source.value else {
                return Err(YamlError {
                    line: Some(source.line),
                    message: format!(
                        "merge key `<<` needs a sequence of mappings, got an item that is {}",
                        source.kind_name()
                    ),
                });
            };
            for e in source_entries {
                if !entries.iter().any(|x| x.key == e.key) {
                    entries.push(e);
                }
            }
        }
    }
    Ok(Value::Map(entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(src: &str) -> Node {
        let mut docs = parse_documents(src).unwrap();
        assert_eq!(docs.len(), 1, "{src}");
        docs.remove(0)
    }

    #[test]
    fn lines_scalars_and_yaml_12_booleans() {
        let n = one("# c\n\na: 1\nb: yes\nc: ~\nd:\ne: 'x'\nf: !!str 12\n");
        assert_eq!(n.line, 3);
        assert_eq!(n.get("a").unwrap().value, Value::Int(1));
        assert_eq!(n.get("a").unwrap().line, 3);
        // YAML 1.2: `yes` is a string, not a boolean.
        assert_eq!(n.get("b").unwrap().value, Value::Str("yes".into()));
        assert!(n.get("c").unwrap().is_null() && n.get("d").unwrap().is_null());
        assert_eq!(n.get("f").unwrap().value, Value::Str("12".into()));
        assert_eq!(n.entry("e").unwrap().key_line, 7);
    }

    #[test]
    fn multi_document_and_empty_documents() {
        let docs = parse_documents("---\n---\na: 1\n---\n# comment only\n...\n").unwrap();
        let kinds: Vec<bool> = docs.iter().map(Node::is_null).collect();
        assert!(kinds.contains(&false));
        assert!(docs.iter().any(|d| d.get("a").is_some()));
        assert!(parse_documents("").unwrap().is_empty());
        assert!(parse_documents("# only a comment\n").unwrap().is_empty());
    }

    #[test]
    fn syntax_errors_and_duplicate_keys_name_the_line() {
        let e = parse_documents("a: 1\nb: [1\n").unwrap_err();
        assert!(
            e.line.is_some() && e.message.starts_with("invalid YAML"),
            "{e:?}"
        );
        let e = parse_documents("a: 1\na: 2\n").unwrap_err();
        assert_eq!(e.line, Some(2));
        assert!(e.message.contains("duplicated key"), "{e:?}");
    }

    #[test]
    fn unquoted_template_action_is_a_non_scalar_key() {
        let e = parse_documents("a: {{ .Values.x }}\n").unwrap_err();
        assert_eq!(e.line, Some(1));
        assert!(e.message.contains("not a scalar"), "{e:?}");
        // A quoted action stays a string; the object reader rejects it where it matters.
        let n = one("a: \"{{ .Values.x }}\"\n");
        assert_eq!(
            n.get("a").unwrap().value,
            Value::Str("{{ .Values.x }}".into())
        );
    }

    #[test]
    fn custom_tags_are_rejected() {
        let e = parse_documents("a: !Ref x\n").unwrap_err();
        assert!(e.message.contains("unsupported YAML tag"), "{e:?}");
    }

    #[test]
    fn anchors_aliases_and_merge_keys() {
        let n = one("base: &b {x: 1, y: 2}\nd:\n  <<: *b\n  y: 3\nm:\n  <<: [*b, {z: 9, x: 7}]\n");
        let d = n.get("d").unwrap();
        assert_eq!(d.get("x").unwrap().value, Value::Int(1));
        assert_eq!(
            d.get("y").unwrap().value,
            Value::Int(3),
            "explicit key wins"
        );
        let m = n.get("m").unwrap();
        assert_eq!(
            m.get("x").unwrap().value,
            Value::Int(1),
            "earlier merge wins"
        );
        assert_eq!(m.get("z").unwrap().value, Value::Int(9));
        let e = parse_documents("a:\n  <<: 5\n").unwrap_err();
        assert!(e.message.contains("merge key"), "{e:?}");
    }

    #[test]
    fn bom_is_ignored_and_non_string_keys_are_stringified() {
        let n = one("\u{feff}1: a\ntrue: b\n");
        assert_eq!(n.get("1").unwrap().value, Value::Str("a".into()));
        assert_eq!(n.get("true").unwrap().value, Value::Str("b".into()));
    }
}
