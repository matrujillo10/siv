use crate::error::{LangError, Result};
use crate::resolved::ResolvedRule;
use siv_ir::Span;
use siv_ir::ast::*;
use siv_ir::ir::CoreLit;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    Prim(PrimType),
    Enum(String),   // Canonical: "Metamodel.Enum"
    Entity(String), // Canonical: "Metamodel.Entity" or "Metamodel.Subset"
    List(Box<Ty>),
}

impl std::fmt::Display for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ty::Prim(p) => write!(f, "{p}"),
            Ty::Enum(e) => write!(f, "enum {e}"),
            Ty::Entity(e) => write!(f, "{e}"),
            Ty::List(inner) => write!(f, "[{inner}]"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct EnumInfo {
    pub canonical: String,
    pub variants: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldInfo {
    pub ty: Ty,
    pub optional: bool,
}

#[derive(Debug, Clone)]
pub struct EntityInfo {
    pub canonical: String,
    pub fields: BTreeMap<String, FieldInfo>,
}

#[derive(Debug, Clone)]
pub struct SubsetInfo {
    pub canonical: String,
    pub parent: String,
}

/// A declared relation. Its identity is the *receiver's canonical name* plus the relation name
/// (`Metamodel.Receiver.rel`), independent of the metamodel that happens to declare it: two
/// relations on `A.Node` and `B.Node` can never collide, and the same `(receiver, name)` pair
/// declared twice is an error.
#[derive(Debug, Clone)]
pub struct RelationInfo {
    pub canonical: String, // "<receiver canonical>.<rel>", e.g. "Compliance.Asset.depends_on"
    pub name: String,
    pub receiver: String, // Canonical entity/subset
    pub params: Vec<String>,
}

impl RelationInfo {
    /// Whether `dotted` names this relation: its canonical name, `Receiver.rel` (receiver
    /// without its metamodel), or the bare relation name.
    pub fn matches_name(&self, dotted: &str) -> bool {
        if self.canonical == dotted || self.name == dotted {
            return true;
        }
        // Type names are plain identifiers, so the receiver's short name follows its last dot.
        let short_recv = self.receiver.rsplit('.').next().unwrap_or(&self.receiver);
        dotted
            .strip_prefix(short_recv)
            .and_then(|r| r.strip_prefix('.'))
            .is_some_and(|r| r == self.name)
    }
}

#[derive(Debug, Clone)]
pub struct MetamodelInfo {
    pub name: String,
    pub enums: BTreeMap<String, EnumInfo>,
    pub entities: BTreeMap<String, EntityInfo>,
    pub subsets: BTreeMap<String, SubsetInfo>,
    pub relations: Vec<RelationInfo>,
}

#[derive(Debug, Clone)]
pub struct RuleSignature {
    pub name: String,
    pub is_opaque: bool,
    pub allow_baseline: bool,
    pub baseline_limit: Option<BaselineLimit>,
    pub temporal: bool,
    pub params: Vec<ParamDecl>,
    pub metamodels: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TypeEnv {
    pub metamodels: BTreeMap<String, MetamodelInfo>,
    pub predicates: BTreeMap<String, PredicateDecl>,
    pub rules: BTreeMap<String, RuleSignature>,
    /// Map canonical type name -> root entity canonical name
    pub root_entity: HashMap<String, String>,
    /// Map canonical subset name -> parent canonical name
    pub subset_parent: HashMap<String, String>,
    /// Map canonical entity/subset name -> EntityInfo fields (inherited from root)
    pub entity_fields: BTreeMap<String, BTreeMap<String, FieldInfo>>,
    /// Map canonical enum name -> variants
    pub enums: HashMap<String, BTreeSet<String>>,
    /// The typechecker's name resolution of every rule body (keyed by dotted rule name): what
    /// lowering consumes. See [`crate::resolved`].
    pub resolved_rules: BTreeMap<String, ResolvedRule>,
}

impl TypeEnv {
    pub fn field_info(&self, canonical_ty: &str, field: &str) -> Option<&FieldInfo> {
        self.entity_fields
            .get(canonical_ty)
            .and_then(|m| m.get(field))
    }

    pub fn is_field_optional(&self, canonical_ty: &str, field: &str) -> bool {
        self.field_info(canonical_ty, field)
            .is_some_and(|fi| fi.optional)
    }

    pub fn is_subtype(&self, child: &str, ancestor: &str) -> bool {
        if child == ancestor {
            return true;
        }
        let mut cur = child;
        let mut visited = HashSet::new();
        visited.insert(cur);
        while let Some(parent) = self.subset_parent.get(cur) {
            if parent == ancestor {
                return true;
            }
            if !visited.insert(parent.as_str()) {
                return false;
            }
            cur = parent;
        }
        false
    }

    /// The metamodel that declares the canonical entity/subset/enum `canonical`.
    ///
    /// Looked up in the metamodel tables instead of splitting the canonical name at its first
    /// dot, so it stays correct for any metamodel name.
    pub fn metamodel_of(&self, canonical: &str) -> Option<&str> {
        self.metamodels
            .values()
            .find(|mm| {
                mm.entities.values().any(|e| e.canonical == canonical)
                    || mm.subsets.values().any(|s| s.canonical == canonical)
                    || mm.enums.values().any(|e| e.canonical == canonical)
            })
            .map(|mm| mm.name.as_str())
    }

    /// Resolves an entity or subset reference written inside a rule, predicate or scenario whose
    /// `on` list is `active_mms`.
    ///
    /// * `Type` is looked up in the active metamodels and must be unambiguous.
    /// * `Metamodel.Type` disambiguates *within* the active metamodels: the qualifier must be one
    ///   of them (spec §4.6).
    ///
    /// An empty `active_mms` means "every metamodel" (used by binders, which are not scoped to a
    /// rule's `on` list).
    pub fn resolve_entity_or_subset(
        &self,
        active_mms: &[String],
        qi: &QualIdent,
    ) -> Result<String> {
        self.lookup_type(&TypeScope::Rule(active_mms), qi)
    }

    /// Resolves a type reference written *inside* the metamodel `home` (a relation's receiver or
    /// target, a subset's parent). Unqualified names see only `home`; a qualified name may name
    /// any metamodel, which is how a relation targets an entity of another layer.
    pub fn resolve_declared_type(&self, home: &str, qi: &QualIdent) -> Result<String> {
        self.lookup_type(&TypeScope::Declaration(home), qi)
    }

    /// Whether an enum named `name` is declared in any of the active metamodels (all of them
    /// when `active_mms` is empty).
    pub fn has_enum_named(&self, active_mms: &[String], name: &str) -> bool {
        self.active_metamodels(active_mms)
            .iter()
            .any(|mm| mm.enums.contains_key(name))
    }

    /// Enum counterpart of [`TypeEnv::resolve_entity_or_subset`].
    pub fn resolve_enum(&self, active_mms: &[String], qi: &QualIdent) -> Result<String> {
        self.lookup_enum(&TypeScope::Rule(active_mms), qi)
    }

    /// Enum counterpart of [`TypeEnv::resolve_declared_type`] (the type of an entity field).
    pub fn resolve_declared_enum(&self, home: &str, qi: &QualIdent) -> Result<String> {
        self.lookup_enum(&TypeScope::Declaration(home), qi)
    }

    fn lookup_type(&self, scope: &TypeScope<'_>, qi: &QualIdent) -> Result<String> {
        match qi.parts.len() {
            2 => {
                let mm = self.qualifier(scope, qi)?;
                let ty_name = &qi.parts[1];
                if let Some(e) = mm.entities.get(ty_name) {
                    return Ok(e.canonical.clone());
                }
                if let Some(s) = mm.subsets.get(ty_name) {
                    return Ok(s.canonical.clone());
                }
                Err(LangError::Type {
                    span: qi.span.clone(),
                    message: format!(
                        "unknown entity or subset '{ty_name}' in metamodel '{}'",
                        mm.name
                    ),
                })
            }
            1 => {
                let ty_name = &qi.parts[0];
                let mut matches = Vec::new();
                for mm in self.search_metamodels(scope) {
                    if let Some(e) = mm.entities.get(ty_name) {
                        matches.push(e.canonical.clone());
                    } else if let Some(s) = mm.subsets.get(ty_name) {
                        matches.push(s.canonical.clone());
                    }
                }
                match matches.len() {
                    0 => Err(LangError::Type {
                        span: qi.span.clone(),
                        message: format!("unknown entity or subset '{ty_name}'"),
                    }),
                    1 => Ok(matches.remove(0)),
                    _ => Err(LangError::Type {
                        span: qi.span.clone(),
                        message: format!(
                            "ambiguous type '{ty_name}'; qualify explicitly (candidates: {})",
                            matches.join(", ")
                        ),
                    }),
                }
            }
            _ => Err(LangError::Type {
                span: qi.span.clone(),
                message: format!("invalid type reference '{}'", qi.as_dotted()),
            }),
        }
    }

    fn lookup_enum(&self, scope: &TypeScope<'_>, qi: &QualIdent) -> Result<String> {
        match qi.parts.len() {
            2 => {
                let mm = self.qualifier(scope, qi)?;
                mm.enums
                    .get(&qi.parts[1])
                    .map(|en| en.canonical.clone())
                    .ok_or_else(|| LangError::Type {
                        span: qi.span.clone(),
                        message: format!(
                            "unknown enum '{}' in metamodel '{}'",
                            qi.parts[1], mm.name
                        ),
                    })
            }
            1 => {
                let en_name = &qi.parts[0];
                let mut matches = Vec::new();
                for mm in self.search_metamodels(scope) {
                    if let Some(en) = mm.enums.get(en_name) {
                        matches.push(en.canonical.clone());
                    }
                }
                match matches.len() {
                    0 => Err(LangError::Type {
                        span: qi.span.clone(),
                        message: format!("unknown enum '{en_name}'"),
                    }),
                    1 => Ok(matches.remove(0)),
                    _ => Err(LangError::Type {
                        span: qi.span.clone(),
                        message: format!(
                            "ambiguous enum '{en_name}'; qualify explicitly (candidates: {})",
                            matches.join(", ")
                        ),
                    }),
                }
            }
            _ => Err(LangError::Type {
                span: qi.span.clone(),
                message: format!("invalid enum reference '{}'", qi.as_dotted()),
            }),
        }
    }

    /// The metamodel named by the qualifier `qi.parts[0]`, which must be visible in `scope`.
    fn qualifier(&self, scope: &TypeScope<'_>, qi: &QualIdent) -> Result<&MetamodelInfo> {
        let mm_name = &qi.parts[0];
        let mm = self
            .metamodels
            .get(mm_name)
            .ok_or_else(|| LangError::Type {
                span: qi.span.clone(),
                message: format!("unknown metamodel '{mm_name}'"),
            })?;
        if let TypeScope::Rule(active) = scope
            && !active.is_empty()
            && !active.iter().any(|a| a == mm_name)
        {
            return Err(LangError::Type {
                span: qi.span.clone(),
                message: format!(
                    "metamodel '{mm_name}' is not in scope here (active metamodels: {}); a qualified name only disambiguates among the metamodels listed in `on`",
                    active.join(", ")
                ),
            });
        }
        Ok(mm)
    }

    fn search_metamodels(&self, scope: &TypeScope<'_>) -> Vec<&MetamodelInfo> {
        match scope {
            TypeScope::Rule(active) => self.active_metamodels(active),
            TypeScope::Declaration(home) => self.metamodels.get(*home).into_iter().collect(),
        }
    }

    /// Resolves `Enum.Variant` or `Metamodel.Enum.Variant` to the canonical enum name.
    pub fn resolve_enum_variant(&self, active_mms: &[String], qi: &QualIdent) -> Result<String> {
        if qi.parts.len() < 2 || qi.parts.len() > 3 {
            return Err(LangError::Type {
                span: qi.span.clone(),
                message: format!("invalid enum variant reference '{}'", qi.as_dotted()),
            });
        }
        let variant = qi.parts.last().unwrap();
        let enum_qi = QualIdent::new(qi.parts[..qi.parts.len() - 1].to_vec(), qi.span.clone());
        let canonical_enum = self.resolve_enum(active_mms, &enum_qi)?;
        let variants = self
            .enums
            .get(&canonical_enum)
            .ok_or_else(|| LangError::Type {
                span: qi.span.clone(),
                message: format!("enum '{canonical_enum}' has no variant table"),
            })?;
        if !variants.contains(variant) {
            return Err(LangError::Type {
                span: qi.span.clone(),
                message: format!(
                    "enum '{canonical_enum}' has no variant '{variant}' (valid: {})",
                    variants.iter().cloned().collect::<Vec<_>>().join(", ")
                ),
            });
        }
        Ok(canonical_enum)
    }

    /// Resolves an enum literal to its canonical, span-free form.
    pub fn resolve_enum_literal(&self, active_mms: &[String], qi: &QualIdent) -> Result<CoreLit> {
        let enum_canonical = self.resolve_enum_variant(active_mms, qi)?;
        Ok(CoreLit::Enum {
            enum_canonical,
            variant: qi.last().to_string(),
        })
    }

    /// The canonical spelling of an enum value found in facts: the bare variant name.
    ///
    /// Extractors and fixtures may write one variant three ways (`Active`, `Status.Active`,
    /// `M.Status.Active`); all denote the same value. Returns the bare variant when `raw` is a
    /// valid spelling of a variant of the enum `canon_enum`, and `None` otherwise (unknown enum,
    /// unknown variant, or a qualifier naming another enum). This is the single definition of
    /// "valid enum spelling" shared by projection, the binder filter evaluator and the certifier;
    /// the bare variant is also what scenario lowering and the counterexample synthesizer emit.
    pub fn canonical_enum_variant(&self, canon_enum: &str, raw: &str) -> Option<&str> {
        let variants = self.enums.get(canon_enum)?;
        if let Some(v) = variants.get(raw) {
            return Some(v.as_str());
        }
        let (prefix, variant) = raw.rsplit_once('.')?;
        let short_enum = canon_enum.rsplit('.').next().unwrap_or(canon_enum);
        if prefix == short_enum || prefix == canon_enum {
            return variants.get(variant).map(String::as_str);
        }
        None
    }

    /// Converts a source literal to its canonical core form, resolving enum references against
    /// `active_mms`.
    pub fn core_literal(&self, active_mms: &[String], lit: &Literal) -> Result<CoreLit> {
        Ok(match lit {
            Literal::String(s) => CoreLit::String(s.clone()),
            Literal::Int(n) => CoreLit::Int(*n),
            Literal::Bool(b) => CoreLit::Bool(*b),
            Literal::EnumRef(qi) => self.resolve_enum_literal(active_mms, qi)?,
        })
    }

    /// Resolves a relation named in a binder (`bind relation ... -> ...`): by canonical name,
    /// `Receiver.rel`, or bare name, across every metamodel.
    pub fn resolve_relation_by_qual(&self, qi: &QualIdent) -> Result<RelationInfo> {
        let dotted = qi.as_dotted();
        let mut matches: Vec<&RelationInfo> = self
            .metamodels
            .values()
            .flat_map(|mm| mm.relations.iter())
            .filter(|rel| rel.matches_name(&dotted))
            .collect();
        match matches.len() {
            0 => Err(LangError::Type {
                span: qi.span.clone(),
                message: format!("unknown relation '{dotted}'"),
            }),
            1 => Ok(matches.remove(0).clone()),
            _ => Err(LangError::Type {
                span: qi.span.clone(),
                message: format!(
                    "ambiguous relation '{dotted}'; qualify as Metamodel.Receiver.relation (candidates: {})",
                    matches
                        .iter()
                        .map(|r| r.canonical.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    /// Resolves the relation `rel_name` called on a value of type `receiver_ty`.
    ///
    /// A relation declared on a type is also callable on its subsets. When several declarations
    /// apply (one on a parent, one on a subset), the most specific receiver wins; only receivers
    /// that are unrelated to each other are ambiguous.
    pub fn find_relation_for_receiver(
        &self,
        active_mms: &[String],
        receiver_ty: &str,
        rel_name: &str,
        span: &Span,
    ) -> Result<RelationInfo> {
        let mut matches: Vec<&RelationInfo> = Vec::new();
        for mm in self.active_metamodels(active_mms) {
            for rel in &mm.relations {
                if rel.name == rel_name && self.is_subtype(receiver_ty, &rel.receiver) {
                    matches.push(rel);
                }
            }
        }
        if matches.is_empty() {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!(
                    "no relation '{rel_name}' declared for receiver type '{receiver_ty}'"
                ),
            });
        }
        let most_specific: Vec<&RelationInfo> = matches
            .iter()
            .copied()
            .filter(|c| {
                matches
                    .iter()
                    .all(|other| self.is_subtype(&c.receiver, &other.receiver))
            })
            .collect();
        match most_specific.as_slice() {
            [only] => Ok((*only).clone()),
            _ => Err(LangError::Type {
                span: span.clone(),
                message: format!(
                    "ambiguous relation '{rel_name}' on receiver '{receiver_ty}' (candidates: {})",
                    matches
                        .iter()
                        .map(|r| r.canonical.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    /// Resolves a relation named as a graph relation (`acyclic(r)`, `reaches(..., via: r)`) in
    /// the active metamodels, and checks that it is binary.
    pub fn find_binary_relation_in_scope(
        &self,
        active_mms: &[String],
        qi: &QualIdent,
    ) -> Result<RelationInfo> {
        let dotted = qi.as_dotted();
        let mut matches: Vec<&RelationInfo> = self
            .active_metamodels(active_mms)
            .into_iter()
            .flat_map(|mm| mm.relations.iter())
            .filter(|rel| rel.matches_name(&dotted))
            .collect();
        match matches.len() {
            0 => Err(LangError::Type {
                span: qi.span.clone(),
                message: format!("unknown relation '{dotted}'"),
            }),
            1 => {
                let rel = matches.remove(0).clone();
                if rel.params.len() != 1 {
                    return Err(LangError::Type {
                        span: qi.span.clone(),
                        message: format!(
                            "graph relation '{}' must be binary (1 argument), found {} arguments",
                            rel.canonical,
                            rel.params.len()
                        ),
                    });
                }
                Ok(rel)
            }
            _ => Err(LangError::Type {
                span: qi.span.clone(),
                message: format!(
                    "ambiguous relation '{dotted}'; qualify as Metamodel.Receiver.relation (candidates: {})",
                    matches
                        .iter()
                        .map(|r| r.canonical.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    fn active_metamodels(&self, active_mms: &[String]) -> Vec<&MetamodelInfo> {
        if active_mms.is_empty() {
            self.metamodels.values().collect()
        } else {
            let mut seen = BTreeSet::new();
            active_mms
                .iter()
                .filter(|m| seen.insert(m.as_str()))
                .filter_map(|m| self.metamodels.get(m))
                .collect()
        }
    }
}

/// Where a type name is being resolved from.
enum TypeScope<'a> {
    /// Inside a rule/predicate/scenario: only the metamodels in its `on` list are visible, and
    /// an empty list means every metamodel (binders).
    Rule(&'a [String]),
    /// Inside the declaration of metamodel `home`: unqualified names see only `home`, qualified
    /// names may reach other metamodels.
    Declaration(&'a str),
}
