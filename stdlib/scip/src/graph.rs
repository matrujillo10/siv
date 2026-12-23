//! From decoded SCIP indexes to `Module` / `Function` / `Type` entities and their relations.
//!
//! All indexes of one scope are resolved together, so a symbol defined in one index and
//! referenced from another (a monorepo with one index per package) links up. A symbol that no
//! index of the scope defines is *external*: it is never an endpoint of `calls`, `uses_type`,
//! `implements` or `overrides`, and only modules become `ExternalModule` import targets.

use crate::index::{
    LoadedIndex, ROLE_DEFINITION, ROLE_IMPORT, Range, enclosing_range, occurrence_error,
    occurrence_range,
};
use crate::options::Options;
use crate::symbol::{
    Class, Resolved, Sym, classify, function_kind, is_abstract_kind, is_python_protocol, type_kind,
};
use scip::types::symbol_information::Kind;
use serde_json::{Value, json};
use siv_extractor_sdk::{ExtractionError, ScopedEmitter};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

type Attrs = BTreeMap<String, Value>;

/// `(project-relative file, 1-based line)`; the smallest one is the canonical location.
type Loc = (String, usize);

#[derive(Default)]
struct SymInfo {
    kind: Option<Kind>,
    impls: BTreeSet<String>,
}

#[derive(Clone)]
struct Def {
    index: usize,
    doc: usize,
    start: (i32, i32),
    enclosing: Option<Range>,
}

struct Entity {
    id: String,
    etype: &'static str,
    attrs: Attrs,
    loc: Loc,
    raws: Vec<String>,
}

#[derive(Clone)]
enum ModRef {
    Internal(String),
    External(String),
}

enum Target {
    Function(String),
    Type(String),
    Other,
}

struct Extent {
    range: Range,
    func: String,
}

#[derive(Default)]
struct Relations {
    edges: BTreeMap<(&'static str, String, String), Loc>,
}

impl Relations {
    fn add(&mut self, name: &'static str, from: &str, to: &str, loc: Loc) {
        let slot = self
            .edges
            .entry((name, from.to_string(), to.to_string()))
            .or_insert_with(|| loc.clone());
        if loc < *slot {
            *slot = loc;
        }
    }
}

struct Resolver {
    cache: HashMap<String, Rc<Resolved>>,
}

impl Resolver {
    fn get(&mut self, raw: &str) -> Result<Rc<Resolved>, String> {
        if let Some(r) = self.cache.get(raw) {
            return Ok(r.clone());
        }
        let r = Rc::new(crate::symbol::resolve(raw)?);
        self.cache.insert(raw.to_string(), r.clone());
        Ok(r)
    }
}

fn min_loc(a: &mut Loc, b: Loc) {
    if b < *a {
        *a = b;
    }
}

struct Builder<'a> {
    indexes: &'a [LoadedIndex],
    opts: &'a Options,
    resolver: Resolver,
    infos: BTreeMap<String, SymInfo>,
    defs: BTreeMap<String, Vec<Def>>,
    /// `(index, document) -> (symbol, definition)` for the definitions made in that document.
    doc_defs: HashMap<(usize, usize), Vec<(String, Def)>>,
    /// Module symbol -> module ID.
    module_of_raw: HashMap<String, String>,
    modules: BTreeMap<String, Entity>,
    types: BTreeMap<String, Entity>,
    functions: BTreeMap<String, Entity>,
    externals: BTreeMap<String, Entity>,
    namespaces: BTreeMap<String, Entity>,
    internal_packages: BTreeSet<(crate::symbol::Lang, String)>,
    rels: Relations,
}

type Classified = (String, Rc<Resolved>, Class, Loc);

fn resolve_in(
    resolver: &mut Resolver,
    indexes: &[LoadedIndex],
    index: usize,
    doc: usize,
    raw: &str,
) -> Result<Rc<Resolved>, ExtractionError> {
    resolver.get(raw).map_err(|e| {
        ExtractionError::at(
            &indexes[index].file,
            None,
            format!(
                "document {:?}: {e}",
                indexes[index].index.documents[doc].relative_path
            ),
        )
    })
}

/// Extracts one scope: every index in `indexes`, resolved together.
pub fn extract_scope(
    indexes: &[LoadedIndex],
    opts: &Options,
    emitter: &mut ScopedEmitter<'_>,
) -> Result<(), ExtractionError> {
    let mut b = Builder {
        indexes,
        opts,
        resolver: Resolver {
            cache: HashMap::new(),
        },
        infos: BTreeMap::new(),
        defs: BTreeMap::new(),
        doc_defs: HashMap::new(),
        module_of_raw: HashMap::new(),
        modules: BTreeMap::new(),
        types: BTreeMap::new(),
        functions: BTreeMap::new(),
        externals: BTreeMap::new(),
        namespaces: BTreeMap::new(),
        internal_packages: BTreeSet::new(),
        rels: Relations::default(),
    };
    b.collect_definitions()?;
    let classified = b.classified();
    b.build_modules(&classified)?;
    b.build_namespaces();
    b.build_types(&classified)?;
    b.build_functions(&classified)?;
    b.structural_relations()?;
    b.reference_relations()?;
    b.emit(emitter)
}

impl<'a> Builder<'a> {
    fn err(&self, index: usize, msg: impl std::fmt::Display) -> ExtractionError {
        ExtractionError::at(&self.indexes[index].file, None, msg.to_string())
    }

    fn resolve(
        &mut self,
        index: usize,
        doc: usize,
        raw: &str,
    ) -> Result<Rc<Resolved>, ExtractionError> {
        resolve_in(&mut self.resolver, self.indexes, index, doc, raw)
    }

    fn merge_info(&mut self, si: &scip::types::SymbolInformation) {
        if si.symbol.is_empty() {
            return;
        }
        let info = self.infos.entry(si.symbol.clone()).or_default();
        if info.kind.is_none()
            && let Ok(k) = si.kind.enum_value()
            && k != Kind::UnspecifiedKind
        {
            info.kind = Some(k);
        }
        for r in &si.relationships {
            if r.is_implementation && !r.symbol.is_empty() {
                info.impls.insert(r.symbol.clone());
            }
        }
    }

    /// Pass 1: symbol information and every definition occurrence of a global symbol.
    fn collect_definitions(&mut self) -> Result<(), ExtractionError> {
        let indexes = self.indexes;
        for (ii, li) in indexes.iter().enumerate() {
            for si in &li.index.external_symbols {
                self.merge_info(si);
            }
            for (di, doc) in li.index.documents.iter().enumerate() {
                for si in &doc.symbols {
                    self.merge_info(si);
                }
                for occ in &doc.occurrences {
                    if occ.symbol.is_empty() || occ.symbol_roles & ROLE_DEFINITION == 0 {
                        continue;
                    }
                    match &*self.resolve(ii, di, &occ.symbol)? {
                        Resolved::Local => continue,
                        Resolved::Unsupported(scheme) => {
                            return Err(self.err(
                                ii,
                                format!(
                                    "document {:?} defines {:?}, a symbol of the unsupported \
                                     indexer scheme {scheme:?} (supported: scip-python, \
                                     scip-typescript, scip-go)",
                                    doc.relative_path, occ.symbol
                                ),
                            ));
                        }
                        Resolved::Global(sym) => {
                            self.internal_packages
                                .insert((sym.lang, sym.package.clone()));
                        }
                    }
                    let range = occurrence_range(occ)
                        .map_err(|e| occurrence_error(li, doc, &occ.symbol, e))?;
                    let enclosing = enclosing_range(occ)
                        .map_err(|e| occurrence_error(li, doc, &occ.symbol, e))?;
                    let def = Def {
                        index: ii,
                        doc: di,
                        start: range.start,
                        enclosing,
                    };
                    self.doc_defs
                        .entry((ii, di))
                        .or_default()
                        .push((occ.symbol.clone(), def.clone()));
                    self.defs.entry(occ.symbol.clone()).or_default().push(def);
                }
            }
        }
        Ok(())
    }

    fn def_loc(&self, d: &Def) -> Loc {
        (
            self.indexes[d.index].doc_paths[d.doc].clone(),
            d.start.0 as usize + 1,
        )
    }

    fn add_entity(target: &mut BTreeMap<String, Entity>, e: Entity) -> Result<(), String> {
        match target.get_mut(&e.id) {
            None => {
                target.insert(e.id.clone(), e);
                Ok(())
            }
            Some(old) => {
                if old.attrs != e.attrs {
                    return Err(format!(
                        "symbols {:?} and {:?} map to the same ID {} with different attributes",
                        old.raws[0], e.raws[0], e.id
                    ));
                }
                min_loc(&mut old.loc, e.loc);
                old.raws.extend(e.raws);
                Ok(())
            }
        }
    }

    fn classified(&self) -> Vec<Classified> {
        let mut out = Vec::new();
        for (raw, defs) in &self.defs {
            // Every key of `defs` resolved successfully in pass 1.
            let res = self.resolver.cache.get(raw).expect("resolved in pass 1");
            let Resolved::Global(sym) = &**res else {
                continue;
            };
            let kind = self.infos.get(raw).and_then(|i| i.kind);
            let Some(class) = classify(sym, kind) else {
                continue;
            };
            let loc = defs
                .iter()
                .map(|d| self.def_loc(d))
                .min()
                .expect("a definition");
            out.push((raw.clone(), res.clone(), class, loc));
        }
        out
    }

    fn build_modules(&mut self, classified: &[Classified]) -> Result<(), ExtractionError> {
        for (raw, res, class, loc) in classified {
            if *class != Class::Module {
                continue;
            }
            let Resolved::Global(sym) = &**res else {
                continue;
            };
            let name = sym.module_name(sym.leading_namespaces().len());
            let mut attrs = Attrs::new();
            attrs.insert("name".into(), json!(name));
            attrs.insert("language".into(), json!(sym.lang.name()));
            attrs.insert("package".into(), json!(sym.package));
            self.module_of_raw.insert(raw.clone(), sym.module_id(&name));
            let e = Entity {
                id: sym.module_id(&name),
                etype: "code.Module",
                attrs,
                loc: loc.clone(),
                raws: vec![raw.clone()],
            };
            Self::add_entity(&mut self.modules, e).map_err(ExtractionError::new)?;
        }
        Ok(())
    }

    /// One `Namespace` per module-name prefix that ends at a segment boundary, with a
    /// `Namespace.contains` edge to every module it is a prefix of (the module itself
    /// included), so a rule can ask "is this module under `shop.domain`" without a string
    /// operation. A namespace is keyed by language, package and prefix; its location is the
    /// smallest location of the modules it contains.
    fn build_namespaces(&mut self) {
        let mut edges: Vec<(String, String, Loc)> = Vec::new();
        for m in self.modules.values() {
            let Resolved::Global(sym) = &*self.resolver.cache[&m.raws[0]] else {
                continue;
            };
            let name = m.attrs["name"].as_str().expect("module name is a string");
            for prefix in sym.lang.name_prefixes(name) {
                let id = format!("namespace:{}:{}:{}", sym.lang.name(), sym.package, prefix);
                let mut attrs = Attrs::new();
                attrs.insert("name".into(), json!(prefix));
                attrs.insert("language".into(), json!(sym.lang.name()));
                attrs.insert("package".into(), json!(sym.package));
                match self.namespaces.get_mut(&id) {
                    Some(e) => min_loc(&mut e.loc, m.loc.clone()),
                    None => {
                        self.namespaces.insert(
                            id.clone(),
                            Entity {
                                id: id.clone(),
                                etype: "code.Namespace",
                                attrs,
                                loc: m.loc.clone(),
                                raws: Vec::new(),
                            },
                        );
                    }
                }
                edges.push((id, m.id.clone(), m.loc.clone()));
            }
        }
        for (ns, module, loc) in edges {
            self.rels.add("code.Namespace.contains", &ns, &module, loc);
        }
    }

    /// The defined module a symbol lives in: the longest leading-namespace prefix that names
    /// one. `(module ID, module name)`.
    fn owner_module(&self, sym: &Sym) -> Option<(String, String)> {
        for len in (1..=sym.leading_namespaces().len()).rev() {
            let name = sym.module_name(len);
            let id = sym.module_id(&name);
            if self.modules.contains_key(&id) {
                return Some((id, name));
            }
        }
        None
    }

    fn build_types(&mut self, classified: &[Classified]) -> Result<(), ExtractionError> {
        for (raw, res, class, loc) in classified {
            if *class != Class::Type {
                continue;
            }
            let Resolved::Global(sym) = &**res else {
                continue;
            };
            // A definition whose module no document defines is not code of this scope
            // (scip-python files some decorated definitions under the decorator's module).
            let Some((_, module_name)) = self.owner_module(sym) else {
                continue;
            };
            let def = &self.defs[raw][0];
            let (ii, di) = (def.index, def.doc);
            let info = self.infos.get(raw);
            let kind = info.and_then(|i| i.kind);
            let impls: Vec<String> = info
                .map(|i| i.impls.iter().cloned().collect())
                .unwrap_or_default();
            let mut is_protocol = false;
            for r in impls {
                if let Resolved::Global(s) = &*self.resolve(ii, di, &r)? {
                    is_protocol |= is_python_protocol(s);
                }
            }
            let mut attrs = Attrs::new();
            attrs.insert("name".into(), json!(sym.last().name));
            attrs.insert(
                "qualified_name".into(),
                json!(format!("{module_name}:{}", sym.member_path())),
            );
            attrs.insert("language".into(), json!(sym.lang.name()));
            attrs.insert("kind".into(), json!(type_kind(kind, is_protocol, sym.lang)));
            let e = Entity {
                id: sym.id(),
                etype: "code.Type",
                attrs,
                loc: loc.clone(),
                raws: vec![raw.clone()],
            };
            Self::add_entity(&mut self.types, e).map_err(ExtractionError::new)?;
        }
        Ok(())
    }

    fn build_functions(&mut self, classified: &[Classified]) -> Result<(), ExtractionError> {
        for (raw, res, class, loc) in classified {
            if *class != Class::Function {
                continue;
            }
            let Resolved::Global(sym) = &**res else {
                continue;
            };
            let Some((_, module_name)) = self.owner_module(sym) else {
                continue;
            };
            let kind = self.infos.get(raw).and_then(|i| i.kind);
            let owner = sym.owner_type_id().filter(|id| self.types.contains_key(id));
            let owner_is_interface = owner
                .as_ref()
                .is_some_and(|id| self.types[id].attrs["kind"] == json!("interface"));
            let abstract_ = kind.is_some_and(is_abstract_kind) || owner_is_interface;
            let from_range = self.defs[raw].iter().all(|d| d.enclosing.is_some());
            // A declaration without a body (interface method) has no calls to attribute.
            let extent = if from_range {
                "enclosing_range"
            } else if abstract_ {
                "none"
            } else {
                "definition_order"
            };
            let mut attrs = Attrs::new();
            attrs.insert("name".into(), json!(sym.last().name));
            attrs.insert(
                "qualified_name".into(),
                json!(format!("{module_name}:{}", sym.member_path())),
            );
            attrs.insert("language".into(), json!(sym.lang.name()));
            attrs.insert(
                "kind".into(),
                json!(function_kind(kind, sym.owner_type_id().is_some())),
            );
            attrs.insert("abstract".into(), json!(abstract_));
            attrs.insert("extent".into(), json!(extent));
            let e = Entity {
                id: sym.id(),
                etype: "code.Function",
                attrs,
                loc: loc.clone(),
                raws: vec![raw.clone()],
            };
            Self::add_entity(&mut self.functions, e).map_err(ExtractionError::new)?;
        }
        Ok(())
    }

    /// `defines_*`, `has_method`, `implements`, `overrides`: from definitions and
    /// `SymbolInformation.relationships`.
    fn structural_relations(&mut self) -> Result<(), ExtractionError> {
        let mut out: Vec<(&'static str, String, String, Loc)> = Vec::new();
        for (map, rel) in [
            (&self.types, "code.Module.defines_type"),
            (&self.functions, "code.Module.defines_function"),
        ] {
            for e in map.values() {
                let raw = &e.raws[0];
                let res = self.resolver.cache[raw].clone();
                let Resolved::Global(sym) = &*res else {
                    continue;
                };
                if let Some((mid, _)) = self.owner_module(sym) {
                    out.push((rel, mid, e.id.clone(), e.loc.clone()));
                }
                if rel == "code.Module.defines_function"
                    && let Some(owner) = sym.owner_type_id()
                    && self.types.contains_key(&owner)
                {
                    out.push(("code.Type.has_method", owner, e.id.clone(), e.loc.clone()));
                }
            }
        }
        for (map, rel, others) in [
            (&self.types, "code.Type.implements", &self.types),
            (&self.functions, "code.Function.overrides", &self.functions),
        ] {
            for e in map.values() {
                for raw in &e.raws {
                    let Some(info) = self.infos.get(raw) else {
                        continue;
                    };
                    for target in &info.impls {
                        let def = &self.defs[raw][0];
                        let r = resolve_in(
                            &mut self.resolver,
                            self.indexes,
                            def.index,
                            def.doc,
                            target,
                        )?;
                        if let Resolved::Global(s) = &*r {
                            let tid = s.id();
                            if tid != e.id && others.contains_key(&tid) {
                                out.push((rel, e.id.clone(), tid, e.loc.clone()));
                            }
                        }
                    }
                }
            }
        }
        for (name, from, to, loc) in out {
            self.rels.add(name, &from, &to, loc);
        }
        Ok(())
    }

    fn module_ref(&mut self, sym: &Sym, doc_loc: &Loc) -> Option<ModRef> {
        if sym.leading_namespaces().is_empty() {
            return None;
        }
        if let Some((id, _)) = self.owner_module(sym) {
            return Some(ModRef::Internal(id));
        }
        if self
            .internal_packages
            .contains(&(sym.lang, sym.package.clone()))
            || !self.opts.external_imports
        {
            return None;
        }
        let name = sym.module_name(sym.external_module_len());
        let id = sym.external_module_id(&name);
        let mut attrs = Attrs::new();
        attrs.insert("name".into(), json!(name));
        attrs.insert("language".into(), json!(sym.lang.name()));
        attrs.insert("package".into(), json!(sym.package));
        match self.externals.get_mut(&id) {
            Some(e) => min_loc(&mut e.loc, doc_loc.clone()),
            None => {
                self.externals.insert(
                    id.clone(),
                    Entity {
                        id: id.clone(),
                        etype: "code.ExternalModule",
                        attrs,
                        loc: doc_loc.clone(),
                        raws: Vec::new(),
                    },
                );
            }
        }
        Some(ModRef::External(id))
    }

    /// Callable extents of one document: each function definition's `enclosing_range`, or, when
    /// the indexer gave none, from the definition up to the next function/type definition in
    /// the document (marked `extent = definition_order` on the function).
    fn extents(&self, index: usize, doc: usize) -> Vec<Extent> {
        let mut boundaries: Vec<(i32, i32)> = Vec::new();
        let mut funcs: Vec<(&String, &Def)> = Vec::new();
        if let Some(defs) = self.doc_defs.get(&(index, doc)) {
            for (raw, d) in defs {
                let res = &self.resolver.cache[raw];
                let Resolved::Global(sym) = &**res else {
                    continue;
                };
                let kind = self.infos.get(raw).and_then(|i| i.kind);
                match classify(sym, kind) {
                    Some(Class::Function) if self.functions.contains_key(&sym.id()) => {
                        boundaries.push(d.start);
                        funcs.push((raw, d));
                    }
                    Some(Class::Type) if self.types.contains_key(&sym.id()) => {
                        boundaries.push(d.start);
                    }
                    _ => {}
                }
            }
        }
        boundaries.sort_unstable();
        let mut out = Vec::new();
        for (raw, d) in funcs {
            let Resolved::Global(sym) = &*self.resolver.cache[raw] else {
                continue;
            };
            if self
                .functions
                .get(&sym.id())
                .is_some_and(|f| f.attrs["extent"] == json!("none"))
            {
                continue;
            }
            let range = d.enclosing.unwrap_or_else(|| {
                let end = boundaries
                    .iter()
                    .copied()
                    .find(|b| *b > d.start)
                    .unwrap_or((i32::MAX, 0));
                Range {
                    start: d.start,
                    end,
                }
            });
            out.push(Extent {
                range,
                func: sym.id(),
            });
        }
        out.sort_by(|a, b| {
            a.range
                .start
                .cmp(&b.range.start)
                .then(b.range.end.cmp(&a.range.end))
                .then(a.func.cmp(&b.func))
        });
        out
    }

    fn target(&self, sym: &Sym) -> Target {
        let id = sym.id();
        if self.functions.contains_key(&id) {
            Target::Function(id)
        } else if self.types.contains_key(&id) {
            Target::Type(id)
        } else {
            Target::Other
        }
    }

    /// `calls`, `uses_type`, `imports`, `imports_external`: from the non-definition occurrences.
    fn reference_relations(&mut self) -> Result<(), ExtractionError> {
        let indexes = self.indexes;
        for (ii, li) in indexes.iter().enumerate() {
            for (di, doc) in li.index.documents.iter().enumerate() {
                let path = &li.doc_paths[di];
                let doc_module = self.document_module(ii, di);
                let extents = self.extents(ii, di);
                // (position, line, target) of the references that need an enclosing function.
                let mut inner: Vec<((i32, i32), usize, Target)> = Vec::new();
                for occ in &doc.occurrences {
                    if occ.symbol.is_empty() || occ.symbol_roles & ROLE_DEFINITION != 0 {
                        continue;
                    }
                    let res = self.resolve(ii, di, &occ.symbol)?;
                    let Resolved::Global(sym) = &*res else {
                        continue;
                    };
                    let range = occurrence_range(occ)
                        .map_err(|e| occurrence_error(li, doc, &occ.symbol, e))?;
                    let line = range.start.0 as usize + 1;
                    let loc: Loc = (path.clone(), line);
                    match self.target(sym) {
                        Target::Other => {}
                        t => inner.push((range.start, line, t)),
                    }
                    let is_import = occ.symbol_roles & ROLE_IMPORT != 0;
                    if (is_import || sym.is_module_like())
                        && let Some(from) = doc_module.as_deref()
                    {
                        match self.module_ref(sym, &loc) {
                            Some(ModRef::Internal(to)) if to != from => {
                                self.rels.add("code.Module.imports", from, &to, loc);
                            }
                            Some(ModRef::External(to)) => {
                                self.rels
                                    .add("code.Module.imports_external", from, &to, loc);
                            }
                            _ => {}
                        }
                    }
                }
                inner.sort_by_key(|(p, _, _)| *p);
                let mut stack: Vec<usize> = Vec::new();
                let mut next = 0;
                for (pos, line, target) in inner {
                    while next < extents.len() && extents[next].range.start <= pos {
                        stack.push(next);
                        next += 1;
                    }
                    while let Some(&top) = stack.last() {
                        if extents[top].range.contains(pos) {
                            break;
                        }
                        stack.pop();
                    }
                    let Some(&top) = stack.last() else { continue };
                    let from = &extents[top].func;
                    let loc: Loc = (path.clone(), line);
                    match target {
                        Target::Function(to) => {
                            self.rels.add("code.Function.calls", from, &to, loc)
                        }
                        Target::Type(to) => {
                            self.rels.add("code.Function.uses_type", from, &to, loc)
                        }
                        Target::Other => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// The module a document defines, when it defines exactly one.
    fn document_module(&self, index: usize, doc: usize) -> Option<String> {
        let found: BTreeSet<&String> = self
            .doc_defs
            .get(&(index, doc))
            .into_iter()
            .flatten()
            .filter_map(|(raw, _)| self.module_of_raw.get(raw))
            .collect();
        (found.len() == 1).then(|| found.into_iter().next().expect("one").clone())
    }

    fn emit(self, emitter: &mut ScopedEmitter<'_>) -> Result<(), ExtractionError> {
        for map in [
            &self.modules,
            &self.namespaces,
            &self.types,
            &self.functions,
            &self.externals,
        ] {
            for e in map.values() {
                emitter.entity(e.id.clone(), e.etype, e.attrs.clone(), &e.loc.0, e.loc.1)?;
            }
        }
        for ((name, from, to), (file, line)) in &self.rels.edges {
            emitter.relation(*name, from.clone(), vec![to.clone()], file, *line)?;
        }
        Ok(())
    }
}
