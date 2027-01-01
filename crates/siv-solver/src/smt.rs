pub(crate) mod text;
use crate::error::{Result, SolverError};
use crate::merger::{MergedModel, MergedRule, bound_class_shared_fields, collect_formula_text};
use siv_ir::ast::{AggKind, ArithOp, Literal, PrimType, ScenarioDecl, ScenarioItem};
use siv_ir::ir::{CoreCmpOp, CoreFormula, CoreTerm};
use siv_ir::ir::{CoreLit, TemporalCheck, previous_base, previous_type};
use siv_lang::typecheck::Ty;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Finite string domain of the encoding.
///
/// Every string literal appearing in the rules (and in a `--can-exist` scenario) gets a stable
/// integer code `0..n_literals`. On top of those, `scope * max(1, string_field_count)` extra codes
/// stand for "some string that is not a literal", enough for every distinct `(entity slot,
/// String field)` pair in the model to hold a distinct non-literal string (so uniqueness rules
/// across multiple `String` fields remain satisfiable). A string attribute ranges over
/// `[0, n_literals + scope * max(1, string_field_count))`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StringPool {
    ids: BTreeMap<String, i64>,
    /// Number of `String`-typed attributes across all root entities (minimum 1 when computing domain).
    fresh_per_slot: usize,
}

impl StringPool {
    /// Builds a pool from literals; codes follow the sorted, de-duplicated literal order.
    pub fn from_literals(mut literals: Vec<String>) -> Self {
        literals.sort();
        literals.dedup();
        let ids = literals
            .into_iter()
            .enumerate()
            .map(|(idx, s)| (s, idx as i64))
            .collect();
        Self {
            ids,
            fresh_per_slot: 1,
        }
    }

    /// Sets how many distinct non-literal string codes to reserve per scope slot (at least 1).
    pub fn with_string_field_count(mut self, count: usize) -> Self {
        self.fresh_per_slot = count.max(1);
        self
    }

    /// Registers a literal that was not known up front (scenario strings); no-op if present.
    pub fn insert(&mut self, literal: &str) {
        if !self.ids.contains_key(literal) {
            let next = self.ids.len() as i64;
            self.ids.insert(literal.to_string(), next);
        }
    }

    pub fn code_of(&self, literal: &str) -> Option<i64> {
        self.ids.get(literal).copied()
    }

    pub fn n_literals(&self) -> usize {
        self.ids.len()
    }

    /// Exclusive upper bound of the string domain for the given scope:
    /// `n_literals + scope * max(1, fresh_per_slot)`.
    pub fn domain_size(&self, scope: usize) -> i64 {
        let extra = scope.saturating_mul(self.fresh_per_slot.max(1));
        self.ids.len().saturating_add(extra).min(i64::MAX as usize) as i64
    }

    /// Decodes a solver code back into a string. Literal codes return the literal; every other
    /// code returns a synthetic string that is unique per code (distinct codes never decode to the
    /// same string, equal codes always decode to the same string) and never equals a literal.
    /// When reading a model use [`SmtEncoder::decode_string`] instead, so that
    /// fresh IDs also satisfy the model's text predicates, including through aliases.
    pub fn decode(&self, code: i64) -> String {
        if let Some((lit, _)) = self.ids.iter().find(|(_, id)| **id == code) {
            return lit.clone();
        }
        let mut s = format!("str_{code}");
        while self.ids.contains_key(&s) {
            s.push('_');
        }
        s
    }
}

/// Bounded finite-domain `QF_LIA` SMT-LIB2 encoder over universe `0..scope`.
pub struct SmtEncoder<'a> {
    pub model: &'a MergedModel,
    pub scope: usize,
    /// String literal pool and non-literal string domain (see [`StringPool`]).
    pub strings: StringPool,
    text: text::TextDomain,
    /// Map SMT `:named` symbol -> human-readable origin label (for unsat core reporting).
    pub named_labels: BTreeMap<String, String>,
    /// Declared reachability closure tables `(via_rel, avoiding_opt) -> prefix`.
    reach_tables: BTreeMap<(String, Option<String>), String>,
    /// Pre-generated SMT-LIB2 lines for reachability closures needed by formulas.
    reach_decls: Vec<String>,
    /// Numbers the `let`-bound names of `min`/`max` folds (`mm<n>_...`), so nested or repeated
    /// aggregates never shadow each other. Deterministic: it follows the encoding order.
    let_counter: usize,
}

impl<'a> SmtEncoder<'a> {
    pub fn new(model: &'a MergedModel, scope: usize) -> Self {
        let mut strings = Vec::new();
        let mut text = text::TextDomain::default();
        let mut vars = Vec::new();
        for r in &model.rules {
            collect_formula_text(&r.formula, &mut strings, &mut text, &mut vars);
            if let Some(w) = &r.when_guard {
                vars.extend(r.for_vars.iter().map(|(v, ty)| (v.as_str(), ty.as_str())));
                collect_formula_text(w, &mut strings, &mut text, &mut vars);
                vars.clear();
            }
        }
        // At most this many distinct fresh values can occur in text-tested
        // fields. Reserve the first IDs for them by renaming fresh values.
        // Untested fields can still equal any of these or use the full pool.
        let sides = if model.has_temporal_rules() { 2 } else { 1 };
        text.resolve_roots(model, scope, sides);
        let fields_per_slot = model
            .env
            .metamodels
            .values()
            .flat_map(|m| m.entities.values())
            .flat_map(|e| e.fields.values())
            .filter(|f| f.ty == Ty::Prim(PrimType::String))
            .count()
            .saturating_mul(sides);
        let strings = StringPool::from_literals(strings).with_string_field_count(fields_per_slot);

        Self {
            model,
            scope,
            strings,
            text,
            named_labels: BTreeMap::new(),
            reach_tables: BTreeMap::new(),
            reach_decls: Vec::new(),
            let_counter: 0,
        }
    }

    pub fn add_scenario_strings(&mut self, sc: &ScenarioDecl) {
        for item in sc
            .items
            .iter()
            .chain(sc.temporal.iter().flat_map(|h| &h.previous))
        {
            if let ScenarioItem::Instance(inst) = item {
                for (_, lit, _) in &inst.fields {
                    if let Literal::String(s) = lit {
                        self.strings.insert(s);
                    }
                }
            }
        }
    }

    /// Emits SMT-LIB2 prelude: logic, declarations for types/subsets/bound-classes/attributes/relations,
    /// and structural axioms.
    ///
    /// The output is deterministic: every iteration is over ordered collections (or sorted), so the
    /// same model always yields byte-identical text.
    ///
    /// Fails closed when a bound class maps to several types that declare the same field with
    /// incompatible types (see [`bound_class_shared_fields`]).
    pub fn emit_prelude(&mut self) -> Result<String> {
        let mut out = String::new();
        out.push_str("(set-option :produce-unsat-cores true)\n");
        out.push_str("(set-option :smt.core.minimize true)\n");
        out.push_str("(set-option :produce-models true)\n");
        out.push_str("(set-logic QF_LIA)\n\n");

        // 1. Membership predicates for every entity & subset
        let mut declared_types: BTreeSet<String> = BTreeSet::new();
        for mm in self.model.env.metamodels.values() {
            for ent in mm.entities.values() {
                declared_types.insert(ent.canonical.clone());
            }
            for sub in mm.subsets.values() {
                declared_types.insert(sub.canonical.clone());
            }
        }
        for ty in &declared_types {
            for i in 0..self.scope {
                out.push_str(&format!("(declare-const {} Bool)\n", in_sym(ty, i)));
            }
        }

        // 2. Membership predicates for bound project classes
        for bc in &self.model.bound_classes {
            for i in 0..self.scope {
                out.push_str(&format!("(declare-const {} Bool)\n", bc_sym(&bc.id, i)));
            }
        }

        // Logical slots align the two snapshots. An extractor's changed flag
        // cannot witness a modification of a current-only entity.
        let temporal = self.model.has_temporal_rules();
        if temporal {
            for i in 0..self.scope {
                // An unpaired addition and deletion require two independent
                // slots, even when the producer reused a textual identifier.
                let mut current = Vec::new();
                let mut old = Vec::new();
                for ty in &declared_types {
                    let now = in_sym(ty, i);
                    let prior = in_sym(&previous_type(ty), i);
                    out.push_str(&format!("(declare-const {prior} Bool)\n"));
                    if !self.model.env.subset_parent.contains_key(ty) {
                        current.push(now);
                        old.push(prior);
                    }
                }
                out.push_str(&format!(
                    "(define-fun paired_{i} () Bool (and {} {}))\n(declare-const modified_{i} Bool)\n(assert (=> modified_{i} paired_{i}))\n",
                    smt_or(&current),smt_or(&old)
                ));
                for (now, prior) in current.iter().zip(&old) {
                    out.push_str(&format!("(assert (=> paired_{i} (= {now} {prior})))\n"));
                }
            }

            // An old instance can be deleted. Witness its complete class on the
            // previous side without requiring a current binding or a pair.
            for bc in self.model.bound_classes.iter().filter(|bc| bc.temporal) {
                let historical = previous_type(&bc.id);
                for i in 0..self.scope {
                    let members: Vec<_> = bc
                        .targets
                        .iter()
                        .map(|ty| in_sym(&previous_type(ty), i))
                        .collect();
                    out.push_str(&format!(
                        "(define-fun {} () Bool {})\n",
                        bc_sym(&historical, i),
                        smt_and(&members)
                    ));
                }
            }
        }

        // 3. Attributes for every root entity (plus presence flags for optional fields).
        //    String attributes range over `[0, domain_size(scope))` (see `StringPool`).
        self.text.declare(&self.strings, &mut out)?;
        for mm in self.model.env.metamodels.values() {
            for ent in mm.entities.values() {
                let previous = temporal.then(|| previous_type(&ent.canonical));
                for root in std::iter::once(ent.canonical.as_str()).chain(previous.as_deref()) {
                    for (fname, finfo) in &ent.fields {
                        for i in 0..self.scope {
                            if finfo.optional {
                                out.push_str(&format!(
                                    "(declare-const {} Bool)\n",
                                    has_sym(root, fname, i)
                                ));
                            }
                            let sym = attr_sym(root, fname, i);
                            match &finfo.ty {
                                Ty::Prim(PrimType::Int) => {
                                    out.push_str(&format!("(declare-const {sym} Int)\n"));
                                    // Fact values of `Int` attributes are `i64` (the runner rejects
                                    // anything else as a data-quality error), so Z3 must not invent
                                    // worlds the runner can never see. Intermediate arithmetic stays
                                    // unbounded (see `docs/spec/siv-language.md`, "Integer semantics").
                                    out.push_str(&format!(
                                        "(assert (and (>= {sym} {}) (<= {sym} {})))\n",
                                        format_smt_int(i64::MIN),
                                        format_smt_int(i64::MAX)
                                    ));
                                }
                                Ty::Prim(PrimType::Bool) => {
                                    out.push_str(&format!("(declare-const {sym} Bool)\n"));
                                }
                                Ty::Prim(PrimType::String) => {
                                    let string_domain = self.string_domain(&ent.canonical, fname);
                                    out.push_str(&format!("(declare-const {sym} Int)\n"));
                                    out.push_str(&format!(
                                        "(assert (and (>= {sym} 0) (< {sym} {string_domain})))\n"
                                    ));
                                }
                                Ty::Enum(enum_canon) => {
                                    let nvars = self
                                        .model
                                        .env
                                        .enums
                                        .get(enum_canon)
                                        .map(|v| v.len())
                                        .unwrap_or(1);
                                    out.push_str(&format!("(declare-const {sym} Int)\n"));
                                    out.push_str(&format!(
                                        "(assert (and (>= {sym} 0) (< {sym} {nvars})))\n"
                                    ));
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }

        // 4. Relations (sorted by canonical name: declaration order of relations is not semantic)
        let relations = self.sorted_relations();
        for rel in &relations {
            let arity = 1 + rel.params.len();
            for tuple in cartesian_slots(self.scope, arity) {
                out.push_str(&format!(
                    "(declare-const {} Bool)\n",
                    rel_sym(&rel.canonical, &tuple)
                ));
            }
        }

        // 5. Structural axioms: subset inheritance (sorted: `subset_parent` is a hash map)
        let subset_parents: BTreeMap<&String, &String> =
            self.model.env.subset_parent.iter().collect();
        for (sub_canon, parent_canon) in subset_parents {
            let mut clauses = Vec::new();
            for i in 0..self.scope {
                clauses.push(format!(
                    "(=> {} {})",
                    in_sym(sub_canon, i),
                    in_sym(parent_canon, i)
                ));
                if temporal {
                    clauses.push(format!(
                        "(=> {} {})",
                        in_sym(&previous_type(sub_canon), i),
                        in_sym(&previous_type(parent_canon), i)
                    ));
                }
            }
            out.push_str(&format!("(assert {})\n", smt_and(&clauses)));
        }

        // 6b. Typed relations: a link can only exist between members of the relation's receiver
        //     and parameter types. Without this, `rel_R_u_v` would be free for slots that belong to
        //     no type, and `reaches` could route through such "phantom" slots (which are also never
        //     members of an `avoiding` subset).
        for rel in &relations {
            let arity = 1 + rel.params.len();
            let mut clauses = Vec::new();
            for tuple in cartesian_slots(self.scope, arity) {
                let mut members = vec![in_sym(&rel.receiver, tuple[0])];
                for (p_idx, p_ty) in rel.params.iter().enumerate() {
                    members.push(in_sym(p_ty, tuple[p_idx + 1]));
                }
                clauses.push(format!(
                    "(=> {} {})",
                    rel_sym(&rel.canonical, &tuple),
                    smt_and(&members)
                ));
            }
            out.push_str(&format!("(assert {})\n", smt_and(&clauses)));
        }

        // 6. Binder axioms: inclusion-based metamodel fusion (named for unsat core)
        for (idx, bc) in self.model.bound_classes.iter().enumerate() {
            let mut clauses = Vec::new();
            for i in 0..self.scope {
                let tgts: Vec<String> = bc.targets.iter().map(|t| in_sym(t, i)).collect();
                clauses.push(format!("(=> {} {})", bc_sym(&bc.id, i), smt_and(&tgts)));
            }
            let name = format!("ax_binder_{idx}");
            self.named_labels
                .insert(name.clone(), format!("binder:{}", bc.id));
            out.push_str(&format!(
                "(assert (! {} :named {name}))\n",
                smt_and(&clauses)
            ));
        }

        // 7b. Shared attributes: a bound class mapped to several types is ONE object. At runtime the
        //     projector keys attributes by `(entity_id, attr_name)`, so a field name shared by two
        //     targets (same type) holds the same value (and the same presence) in both. Attributes
        //     are encoded per root entity, so equate them for every member of the bound class.
        for (idx, bc) in self.model.bound_classes.iter().enumerate() {
            let shared = bound_class_shared_fields(&self.model.env, bc)?;
            let mut clauses = Vec::new();
            for sf in &shared {
                let previous = (temporal && bc.temporal).then(|| {
                    sf.members
                        .iter()
                        .map(|(root, opt)| (previous_type(root), *opt))
                        .collect::<Vec<_>>()
                });
                for (historical, members) in std::iter::once((false, &sf.members))
                    .chain(previous.as_ref().map(|roots| (true, roots)))
                {
                    for i in 0..self.scope {
                        let mut conj = Vec::new();
                        let (first_root, first_opt) = &members[0];
                        for (root, opt) in &members[1..] {
                            let eq = format!(
                                "(= {} {})",
                                attr_sym(first_root, &sf.field, i),
                                attr_sym(root, &sf.field, i)
                            );
                            match (*first_opt, *opt) {
                                (false, false) => conj.push(eq),
                                (true, false) => {
                                    conj.push(has_sym(first_root, &sf.field, i));
                                    conj.push(eq);
                                }
                                (false, true) => {
                                    conj.push(has_sym(root, &sf.field, i));
                                    conj.push(eq);
                                }
                                (true, true) => {
                                    let h1 = has_sym(first_root, &sf.field, i);
                                    let h2 = has_sym(root, &sf.field, i);
                                    conj.push(format!("(= {h1} {h2})"));
                                    conj.push(format!("(=> {h1} {eq})"));
                                }
                            }
                        }
                        let fused = if historical {
                            // A deleted object can have no current binding. If its
                            // roots share one old slot, they share one old value.
                            smt_and(
                                &members
                                    .iter()
                                    .map(|(root, _)| in_sym(root, i))
                                    .collect::<Vec<_>>(),
                            )
                        } else {
                            bc_sym(&bc.id, i)
                        };
                        clauses.push(format!("(=> {fused} {})", smt_and(&conj)));
                    }
                }
            }
            if !clauses.is_empty() {
                let name = format!("ax_binder_attrs_{idx}");
                self.named_labels
                    .insert(name.clone(), format!("binder_shared_attrs:{}", bc.id));
                out.push_str(&format!(
                    "(assert (! {} :named {name}))\n",
                    smt_and(&clauses)
                ));
            }
        }

        // 7. Relation binding implications (named for unsat core)
        for (idx, br) in self.model.bound_relations.iter().enumerate() {
            let arity = 1 + br.source_params.len();
            let mut clauses = Vec::new();
            for tuple in cartesian_slots(self.scope, arity) {
                let mut lhs = vec![in_sym(&br.source_receiver, tuple[0])];
                for (p_idx, p_ty) in br.source_params.iter().enumerate() {
                    lhs.push(in_sym(p_ty, tuple[p_idx + 1]));
                }
                lhs.push(rel_sym(&br.source_canonical, &tuple));

                let mut rhs = vec![in_sym(&br.target_receiver, tuple[0])];
                for (p_idx, p_ty) in br.target_params.iter().enumerate() {
                    rhs.push(in_sym(p_ty, tuple[p_idx + 1]));
                }
                rhs.push(rel_sym(&br.target_canonical, &tuple));

                clauses.push(format!("(=> {} {})", smt_and(&lhs), smt_and(&rhs)));
            }
            let name = format!("ax_bind_rel_{idx}");
            self.named_labels
                .insert(name.clone(), format!("bind_relation:{}", br.id));
            out.push_str(&format!(
                "(assert (! {} :named {name}))\n",
                smt_and(&clauses)
            ));
        }

        Ok(out)
    }

    /// All relations of all metamodels, ordered by canonical name.
    fn sorted_relations(&self) -> Vec<&siv_lang::typecheck::RelationInfo> {
        let mut rels: Vec<&siv_lang::typecheck::RelationInfo> = self
            .model
            .env
            .metamodels
            .values()
            .flat_map(|mm| mm.relations.iter())
            .collect();
        rels.sort_by(|a, b| a.canonical.cmp(&b.canonical));
        rels
    }

    /// Encodes the obligation itself. Runtime exceptions may excuse violations, but must
    /// never weaken consistency, redundancy, witness or synthesis queries.
    /// Any lazily created reachability helper declarations are returned via `take_pending_decls()`.
    pub fn encode_rule(&mut self, rule: &MergedRule) -> Result<String> {
        self.encode_formula(&rule.formula, &HashMap::new(), &HashMap::new())
    }

    /// Encodes a non-vacuous existence check: `exists v1: T1, ... . extra_guard(v...)`
    pub fn encode_exists_tuple(
        &mut self,
        vars: &[(String, String)],
        bound_class_override: Option<(&str, &str)>, // (var_name, bound_class_id)
        guard: Option<&CoreFormula>,
    ) -> Result<String> {
        let candidate_vars: Vec<(String, Vec<String>)> = vars
            .iter()
            .map(|(name, ty)| (name.clone(), vec![ty.clone()]))
            .collect();
        let mut var_slots = HashMap::new();
        let mut var_types = HashMap::new();
        self.encode_exists_rec(
            &candidate_vars,
            0,
            bound_class_override,
            guard,
            &mut var_slots,
            &mut var_types,
        )
    }

    fn encode_exists_rec(
        &mut self,
        vars: &[(String, Vec<String>)],
        idx: usize,
        bc_override: Option<(&str, &str)>,
        guard: Option<&CoreFormula>,
        var_slots: &mut HashMap<String, usize>,
        var_types: &mut HashMap<String, Vec<String>>,
    ) -> Result<String> {
        if idx == vars.len() {
            return match guard {
                Some(g) => self.encode_formula(g, var_slots, var_types),
                None => Ok("true".to_string()),
            };
        }
        let (vname, vcandidates) = &vars[idx];
        let primary_ty = vcandidates.first().ok_or_else(|| {
            SolverError::Encoding(format!("internal error: variable '{vname}' has no types"))
        })?;
        let mut disjuncts = Vec::with_capacity(self.scope);
        for slot in 0..self.scope {
            var_slots.insert(vname.clone(), slot);
            var_types.insert(vname.clone(), vcandidates.clone());
            let mem = match bc_override {
                // A binding to a parent does not itself witness the subset
                // on which the rule is quantified. Require both memberships.
                Some((ov_var, bc_id)) if ov_var == vname => {
                    smt_and(&[in_sym(primary_ty, slot), bc_sym(bc_id, slot)])
                }
                _ => in_sym(primary_ty, slot),
            };
            let rest =
                self.encode_exists_rec(vars, idx + 1, bc_override, guard, var_slots, var_types)?;
            disjuncts.push(smt_and(&[mem, rest]));
        }
        var_slots.remove(vname);
        var_types.remove(vname);
        Ok(smt_or(&disjuncts))
    }

    /// Encodes a `.siv` `scenario` block as an SMT assertion for `--can-exist` (Query 5).
    pub fn encode_scenario(&mut self, sc: &ScenarioDecl) -> Result<String> {
        let active_mms: Vec<String> = sc.metamodels.iter().map(|m| m.as_dotted()).collect();
        let mut inst_slots: HashMap<String, (usize, String)> = HashMap::new();
        let mut constraints = Vec::new();
        let mut next_slot = 0usize;

        let temporal = self.model.has_temporal_rules();
        if temporal && sc.temporal.is_none() {
            return Err(SolverError::Encoding(format!(
                "scenario '{}' and active rules must agree on temporal context. Supply both previous {{ ... }} and current {{ ... }} for a temporal comparison",
                sc.name
            )));
        }
        let mut assign = |inst: &siv_ir::ast::InstanceDecl,
                          prior: bool,
                          current_slot: Option<usize>|
         -> Result<(usize, String)> {
            let slot = current_slot.unwrap_or_else(|| {
                let i = next_slot;
                next_slot += 1;
                i
            });
            if slot >= self.scope {
                return Err(SolverError::Encoding(format!(
                    "scenario '{}' has more instances than solver scope {} (increase --scope)",
                    sc.name, self.scope
                )));
            }
            let canon_ty = self
                .model
                .env
                .resolve_entity_or_subset(&active_mms, &inst.ty)?;
            let root = self
                .model
                .env
                .root_entity
                .get(&canon_ty)
                .unwrap_or(&canon_ty);
            let root_ty = if prior {
                previous_type(root)
            } else {
                root.clone()
            };
            constraints.push(if prior {
                in_sym(&previous_type(&canon_ty), slot)
            } else {
                in_sym(&canon_ty, slot)
            });
            let mut provided_fields = BTreeSet::new();
            for (fname, flit, _) in &inst.fields {
                provided_fields.insert(fname.as_str());
                if self.model.env.is_field_optional(root, fname) {
                    constraints.push(has_sym(&root_ty, fname, slot));
                }
                let sym = attr_sym(&root_ty, fname, slot);
                let core = self.model.env.core_literal(&active_mms, flit)?;
                let val = self.encode_literal(&core)?;
                constraints.push(format!("(= {sym} {val})"));
            }
            if let Some(fields) = self.model.env.entity_fields.get(root) {
                for (fname, finfo) in fields {
                    if finfo.optional && !provided_fields.contains(fname.as_str()) {
                        constraints.push(format!("(not {})", has_sym(&root_ty, fname, slot)));
                    }
                }
            }
            Ok((slot, canon_ty))
        };
        for item in &sc.items {
            if let ScenarioItem::Instance(inst) = item {
                inst_slots.insert(inst.name.clone(), assign(inst, false, None)?);
            }
        }
        if temporal && let Some(history) = &sc.temporal {
            let mut pairs = BTreeMap::new();
            let mut flags = BTreeMap::new();
            for pair in &history.pairs {
                let (slot, _) = inst_slots.get(&pair.current).ok_or_else(|| {
                    SolverError::Encoding(format!("unknown current instance '{}'", pair.current))
                })?;
                pairs.insert(&pair.previous, *slot);
                flags.insert(*slot, pair.modified);
            }
            // Historical edges are type-checked independently. The current
            // rule language only reads scalar data from the previous side.
            for item in &history.previous {
                if let ScenarioItem::Instance(inst) = item {
                    assign(inst, true, pairs.get(&inst.name).copied())?;
                }
            }
            for slot in 0..next_slot {
                if let Some(modified) = flags.get(&slot) {
                    constraints.push(format!("(= modified_{slot} {modified})"));
                } else {
                    constraints.push(format!("(not paired_{slot})"));
                }
            }
        }

        for item in &sc.items {
            if let ScenarioItem::RelFact(rf) = item {
                let (recv_slot, recv_ty) = inst_slots.get(&rf.receiver).ok_or_else(|| {
                    SolverError::Encoding(format!(
                        "undeclared instance '{}' in scenario '{}'",
                        rf.receiver, sc.name
                    ))
                })?;
                let rel = self.model.env.find_relation_for_receiver(
                    &active_mms,
                    recv_ty,
                    &rf.relation,
                    &rf.span,
                )?;
                let mut tuple = vec![*recv_slot];
                for arg in &rf.args {
                    let (aslot, _) = inst_slots.get(arg).ok_or_else(|| {
                        SolverError::Encoding(format!(
                            "undeclared instance '{arg}' in scenario '{}'",
                            sc.name
                        ))
                    })?;
                    tuple.push(*aslot);
                }
                constraints.push(rel_sym(&rel.canonical, &tuple));
            }
        }

        Ok(smt_and(&constraints))
    }

    pub fn take_pending_decls(&mut self) -> String {
        let joined = self.reach_decls.join("\n");
        self.reach_decls.clear();
        joined
    }

    pub fn encode_formula(
        &mut self,
        f: &CoreFormula,
        var_slots: &HashMap<String, usize>,
        var_types: &HashMap<String, Vec<String>>,
    ) -> Result<String> {
        match f {
            CoreFormula::BoolLit(b) => Ok(if *b { "true" } else { "false" }.to_string()),
            CoreFormula::Not(inner) => {
                let s = self.encode_formula(inner, var_slots, var_types)?;
                Ok(format!("(not {s})"))
            }
            CoreFormula::And(parts) => {
                let mut out = Vec::with_capacity(parts.len());
                for p in parts {
                    out.push(self.encode_formula(p, var_slots, var_types)?);
                }
                Ok(smt_and(&out))
            }
            CoreFormula::Or(parts) => {
                let mut out = Vec::with_capacity(parts.len());
                for p in parts {
                    out.push(self.encode_formula(p, var_slots, var_types)?);
                }
                Ok(smt_or(&out))
            }
            CoreFormula::Implies(a, b) => {
                let sa = self.encode_formula(a, var_slots, var_types)?;
                let sb = self.encode_formula(b, var_slots, var_types)?;
                Ok(format!("(=> {sa} {sb})"))
            }
            CoreFormula::Forall { var, ty, body } => {
                let mut clauses = Vec::with_capacity(self.scope);
                let mut next_slots = var_slots.clone();
                let mut next_types = var_types.clone();
                next_types.insert(var.clone(), vec![ty.clone()]);
                for slot in 0..self.scope {
                    next_slots.insert(var.clone(), slot);
                    let b = self.encode_formula(body, &next_slots, &next_types)?;
                    clauses.push(format!("(=> {} {b})", in_sym(ty, slot)));
                }
                Ok(smt_and(&clauses))
            }
            CoreFormula::Exists { var, ty, body } => {
                let mut disjuncts = Vec::with_capacity(self.scope);
                let mut next_slots = var_slots.clone();
                let mut next_types = var_types.clone();
                next_types.insert(var.clone(), vec![ty.clone()]);
                for slot in 0..self.scope {
                    next_slots.insert(var.clone(), slot);
                    let b = self.encode_formula(body, &next_slots, &next_types)?;
                    disjuncts.push(smt_and(&[in_sym(ty, slot), b]));
                }
                Ok(smt_or(&disjuncts))
            }
            CoreFormula::Rel {
                name,
                receiver,
                args,
            } => {
                let rslot = *var_slots.get(receiver).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound variable '{receiver}' in relation"))
                })?;
                let mut tuple = vec![rslot];
                for a in args {
                    let aslot = *var_slots.get(a).ok_or_else(|| {
                        SolverError::Encoding(format!("unbound variable '{a}' in relation"))
                    })?;
                    tuple.push(aslot);
                }
                Ok(rel_sym(name, &tuple))
            }
            CoreFormula::Reaches {
                from,
                to,
                via,
                avoiding,
            } => {
                let fslot = *var_slots.get(from).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound variable '{from}' in reaches()"))
                })?;
                let tslot = *var_slots.get(to).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound variable '{to}' in reaches()"))
                })?;
                let prefix = self.ensure_reach_table(via, avoiding.as_deref());
                Ok(format!("{prefix}_step{}_{fslot}_{tslot}", self.scope))
            }
            CoreFormula::Temporal { var, check } => {
                let slot = var_slots.get(var).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound temporal variable '{var}'"))
                })?;
                Ok(match check {
                    TemporalCheck::HasCurrent | TemporalCheck::HasPrevious => {
                        format!("paired_{slot}")
                    }
                    TemporalCheck::Modified => format!("modified_{slot}"),
                })
            }
            CoreFormula::HasPrevious { var, field } => {
                let slot = *var_slots.get(var).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound variable '{var}' in has(previous...)"))
                })?;
                let root = self.resolve_field_root(var, field, var_types)?;
                Ok(has_sym(&previous_type(&root), field, slot))
            }
            CoreFormula::Has { var, field } => {
                let slot = *var_slots.get(var).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound variable '{var}' in has()"))
                })?;
                let root = self.resolve_field_root(var, field, var_types)?;
                if self.model.env.is_field_optional(&root, field) {
                    Ok(has_sym(&root, field, slot))
                } else {
                    Ok("true".to_string())
                }
            }
            CoreFormula::Cmp { op, left, right } => {
                let mut opt_guards = Vec::new();
                self.collect_term_optional_guards(left, var_slots, var_types, &mut opt_guards)?;
                self.collect_term_optional_guards(right, var_slots, var_types, &mut opt_guards)?;
                let sl = self.encode_term(left, var_slots, var_types)?;
                let sr = self.encode_term(right, var_slots, var_types)?;
                let expr = match op {
                    CoreCmpOp::Eq => format!("(= {sl} {sr})"),
                    CoreCmpOp::Ne => format!("(not (= {sl} {sr}))"),
                    CoreCmpOp::Lt => format!("(< {sl} {sr})"),
                    CoreCmpOp::Le => format!("(<= {sl} {sr})"),
                    CoreCmpOp::Gt => format!("(> {sl} {sr})"),
                    CoreCmpOp::Ge => format!("(>= {sl} {sr})"),
                    CoreCmpOp::StartsWith | CoreCmpOp::EndsWith | CoreCmpOp::Contains => {
                        self.text.test(*op, left, right, &sl)?
                    }
                };
                if opt_guards.is_empty() {
                    Ok(expr)
                } else {
                    opt_guards.sort();
                    opt_guards.dedup();
                    opt_guards.push(expr);
                    Ok(smt_and(&opt_guards))
                }
            }
        }
    }

    fn resolve_field_root(
        &self,
        var: &str,
        field: &str,
        var_types: &HashMap<String, Vec<String>>,
    ) -> Result<String> {
        let candidates = var_types
            .get(var)
            .ok_or_else(|| SolverError::Encoding(format!("unknown type for variable '{var}'")))?;
        for cand in candidates {
            let cand = previous_base(cand).unwrap_or(cand);
            let root = self
                .model
                .env
                .root_entity
                .get(cand)
                .map(String::as_str)
                .unwrap_or(cand);
            if self.model.env.field_info(root, field).is_some() {
                return Ok(root.to_string());
            }
        }
        Err(SolverError::Encoding(format!(
            "unknown field '{field}' on variable '{var}' (candidate types: {})",
            candidates.join(", ")
        )))
    }

    fn encode_term(
        &mut self,
        t: &CoreTerm,
        var_slots: &HashMap<String, usize>,
        var_types: &HashMap<String, Vec<String>>,
    ) -> Result<String> {
        match t {
            CoreTerm::PreviousAttr { var, field } => {
                let slot = *var_slots.get(var).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound temporal variable '{var}'"))
                })?;
                let root = self.resolve_field_root(var, field, var_types)?;
                Ok(attr_sym(&previous_type(&root), field, slot))
            }
            CoreTerm::Attr { var, field } => {
                let slot = *var_slots.get(var).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound variable '{var}' in attribute"))
                })?;
                let root = self.resolve_field_root(var, field, var_types)?;
                Ok(attr_sym(&root, field, slot))
            }
            CoreTerm::Var(v) => {
                let slot = *var_slots.get(v).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound variable '{v}' in term"))
                })?;
                Ok(slot.to_string())
            }
            CoreTerm::Literal(lit) => self.encode_literal(lit),
            CoreTerm::Arith { op, left, right } => {
                let sl = self.encode_term(left, var_slots, var_types)?;
                let sr = self.encode_term(right, var_slots, var_types)?;
                let sym = match op {
                    ArithOp::Add => "+",
                    ArithOp::Sub => "-",
                };
                Ok(format!("({sym} {sl} {sr})"))
            }
            CoreTerm::Scale { coeff, term } => {
                let st = self.encode_term(term, var_slots, var_types)?;
                Ok(format!("(* {} {st})", format_smt_int(*coeff)))
            }
            CoreTerm::Count { var, ty, filter } => {
                let mut terms = Vec::with_capacity(self.scope);
                let mut next_slots = var_slots.clone();
                let mut next_types = var_types.clone();
                next_types.insert(var.clone(), vec![ty.clone()]);
                for slot in 0..self.scope {
                    next_slots.insert(var.clone(), slot);
                    let cond = match filter {
                        Some(f) => {
                            let fs = self.encode_formula(f, &next_slots, &next_types)?;
                            smt_and(&[in_sym(ty, slot), fs])
                        }
                        None => in_sym(ty, slot),
                    };
                    terms.push(format!("(ite {cond} 1 0)"));
                }
                Ok(format!("(+ {})", terms.join(" ")))
            }
            CoreTerm::Aggregate {
                kind,
                value,
                var,
                ty,
                filter,
            } => {
                let mut next_slots = var_slots.clone();
                let mut next_types = var_types.clone();
                next_types.insert(var.clone(), vec![ty.clone()]);

                match kind {
                    AggKind::Sum => {
                        let mut terms = Vec::with_capacity(self.scope);
                        for slot in 0..self.scope {
                            next_slots.insert(var.clone(), slot);
                            let mut cond_parts = vec![in_sym(ty, slot)];
                            if let Some(f) = filter {
                                cond_parts.push(self.encode_formula(
                                    f,
                                    &next_slots,
                                    &next_types,
                                )?);
                            }
                            self.collect_term_optional_guards(
                                value,
                                &next_slots,
                                &next_types,
                                &mut cond_parts,
                            )?;
                            let cond = smt_and(&cond_parts);
                            let val = self.encode_term(value, &next_slots, &next_types)?;
                            terms.push(format!("(ite {cond} {val} 0)"));
                        }
                        Ok(format!("(+ {})", terms.join(" ")))
                    }
                    AggKind::Min | AggKind::Max => {
                        let cmp = if *kind == AggKind::Min { "<" } else { ">" };
                        // Fold active values with sentinel tracking. The accumulator is threaded
                        // through nested `let`s instead of being substituted textually: each step
                        // refers to the previous accumulator (and "seen any" flag) several times,
                        // so textual substitution doubled the term per slot (size `2^scope`),
                        // whereas the `let` chain is linear in `scope`.
                        let id = self.let_counter;
                        self.let_counter += 1;
                        let mut acc_val = "0".to_string();
                        let mut acc_has = "false".to_string();
                        let mut open_lets = 0usize;
                        let mut out = String::new();
                        for slot in 0..self.scope {
                            next_slots.insert(var.clone(), slot);
                            let mut cond_parts = vec![in_sym(ty, slot)];
                            if let Some(f) = filter {
                                cond_parts.push(self.encode_formula(
                                    f,
                                    &next_slots,
                                    &next_types,
                                )?);
                            }
                            self.collect_term_optional_guards(
                                value,
                                &next_slots,
                                &next_types,
                                &mut cond_parts,
                            )?;
                            let cond = smt_and(&cond_parts);
                            let val = self.encode_term(value, &next_slots, &next_types)?;
                            let (c, v) = (format!("mm{id}_c{slot}"), format!("mm{id}_v{slot}"));
                            let (a, h) = (format!("mm{id}_a{slot}"), format!("mm{id}_h{slot}"));
                            out.push_str(&format!(
                                "(let (({c} {cond}) ({v} {val})) (let (({a} (ite (and {c} (or (not {acc_has}) ({cmp} {v} {acc_val}))) {v} {acc_val})) ({h} (or {acc_has} {c}))) "
                            ));
                            open_lets += 2;
                            acc_val = a;
                            acc_has = h;
                        }
                        out.push_str(&acc_val);
                        out.push_str(&")".repeat(open_lets));
                        Ok(out)
                    }
                }
            }
        }
    }

    /// Collects `has_<entity>_<field>_<slot>` guards for any optional attribute referenced directly
    /// (or through linear arithmetic) in `t`. Strict bivalued semantics require any comparison atom
    /// touching an absent optional field to evaluate to `false`.
    fn collect_term_optional_guards(
        &self,
        t: &CoreTerm,
        var_slots: &HashMap<String, usize>,
        var_types: &HashMap<String, Vec<String>>,
        out: &mut Vec<String>,
    ) -> Result<()> {
        match t {
            CoreTerm::PreviousAttr { var, field } => {
                let slot = var_slots.get(var).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound temporal variable '{var}'"))
                })?;
                if !var_types
                    .get(var)
                    .is_some_and(|types| types.iter().any(|ty| previous_base(ty).is_some()))
                {
                    out.push(format!("paired_{slot}"));
                }
                let root = self.resolve_field_root(var, field, var_types)?;
                if self.model.env.is_field_optional(&root, field) {
                    out.push(has_sym(&previous_type(&root), field, *slot));
                }
                Ok(())
            }
            CoreTerm::Attr { var, field } => {
                let slot = *var_slots.get(var).ok_or_else(|| {
                    SolverError::Encoding(format!("unbound variable '{var}' in attribute"))
                })?;
                let root = self.resolve_field_root(var, field, var_types)?;
                if self.model.env.is_field_optional(&root, field) {
                    out.push(has_sym(&root, field, slot));
                }
                Ok(())
            }
            CoreTerm::Arith { left, right, .. } => {
                self.collect_term_optional_guards(left, var_slots, var_types, out)?;
                self.collect_term_optional_guards(right, var_slots, var_types, out)
            }
            CoreTerm::Scale { term, .. } => {
                self.collect_term_optional_guards(term, var_slots, var_types, out)
            }
            CoreTerm::Var(_)
            | CoreTerm::Literal(_)
            | CoreTerm::Count { .. }
            | CoreTerm::Aggregate { .. } => Ok(()),
        }
    }

    /// Encodes a canonical literal. Enum variants are numbered by their position in the
    /// canonical enum's variant list; nothing here resolves a name.
    fn encode_literal(&self, lit: &CoreLit) -> Result<String> {
        match lit {
            CoreLit::Int(n) => Ok(format_smt_int(*n)),
            CoreLit::Bool(b) => Ok(if *b { "true" } else { "false" }.to_string()),
            CoreLit::String(s) => {
                let id = self.strings.code_of(s).ok_or_else(|| {
                    SolverError::Encoding(format!(
                        "internal error: string literal {s:?} was not registered in the SMT string pool"
                    ))
                })?;
                Ok(id.to_string())
            }
            CoreLit::Enum {
                enum_canonical,
                variant,
            } => {
                let variants = self.model.env.enums.get(enum_canonical).ok_or_else(|| {
                    SolverError::Encoding(format!("unknown enum '{enum_canonical}' in literal"))
                })?;
                let idx = variants.iter().position(|v| v == variant).ok_or_else(|| {
                    SolverError::Encoding(format!(
                        "unknown variant '{variant}' in enum '{enum_canonical}'"
                    ))
                })?;
                Ok(idx.to_string())
            }
        }
    }

    fn ensure_reach_table(&mut self, via: &str, avoiding: Option<&str>) -> String {
        let key = (via.to_string(), avoiding.map(String::from));
        if let Some(existing) = self.reach_tables.get(&key) {
            return existing.clone();
        }
        let id = self.reach_tables.len();
        let prefix = format!("reach_{id}");
        self.reach_tables.insert(key, prefix.clone());

        // Step 1: direct edge
        for u in 0..self.scope {
            for v in 0..self.scope {
                let edge = rel_sym(via, &[u, v]);
                self.reach_decls.push(format!(
                    "(define-fun {prefix}_step1_{u}_{v} () Bool {edge})"
                ));
            }
        }
        // Steps 2..=scope: transitive closure via intermediate nodes not in `avoiding`
        for step in 2..=self.scope {
            let prev = step - 1;
            for u in 0..self.scope {
                for v in 0..self.scope {
                    let mut opts = vec![format!("{prefix}_step{prev}_{u}_{v}")];
                    for m in 0..self.scope {
                        let mut hop = vec![
                            format!("{prefix}_step{prev}_{u}_{m}"),
                            rel_sym(via, &[m, v]),
                        ];
                        if let Some(av) = avoiding {
                            hop.push(format!("(not {})", in_sym(av, m)));
                        }
                        opts.push(smt_and(&hop));
                    }
                    self.reach_decls.push(format!(
                        "(define-fun {prefix}_step{step}_{u}_{v} () Bool {})",
                        smt_or(&opts)
                    ));
                }
            }
        }
        prefix
    }

    pub fn human_label(&self, smt_name: &str) -> String {
        self.named_labels
            .get(smt_name)
            .cloned()
            .unwrap_or_else(|| smt_name.to_string())
    }
}

/// Maps an arbitrary name to text that is a valid SMT-LIB simple-symbol fragment and contains **no
/// underscore**, injectively: `sanitize(a) == sanitize(b)` implies `a == b`.
///
/// ASCII alphanumerics and `.` pass through unchanged. `_` becomes `$u`, `$` becomes `$$`, and every
/// other character becomes `$x<hex code point>$`. Because the output never contains `_`, the `_`
/// used by the `*_sym` helpers to join components (`attr_<root>_<field>_<slot>`) is unambiguous too,
/// so `A.b_c`/`A_b.c` and `("A", "b_c")`/`("A_b", "c")` yield distinct symbols.
pub fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            c if c.is_ascii_alphanumeric() || c == '.' => out.push(c),
            '_' => out.push_str("$u"),
            '$' => out.push_str("$$"),
            c => out.push_str(&format!("$x{:x}$", c as u32)),
        }
    }
    out
}

pub fn in_sym(canonical_ty: &str, slot: usize) -> String {
    format!("in_{}_{slot}", sanitize(canonical_ty))
}

pub fn bc_sym(bc_id: &str, slot: usize) -> String {
    format!("bc_{}_{slot}", sanitize(bc_id))
}

pub fn attr_sym(root_entity: &str, field: &str, slot: usize) -> String {
    format!("attr_{}_{}_{slot}", sanitize(root_entity), sanitize(field))
}

pub fn has_sym(root_entity: &str, field: &str, slot: usize) -> String {
    format!("has_{}_{}_{slot}", sanitize(root_entity), sanitize(field))
}

pub fn rel_sym(canonical_rel: &str, tuple: &[usize]) -> String {
    let suffix: Vec<String> = tuple.iter().map(usize::to_string).collect();
    format!("rel_{}_{}", sanitize(canonical_rel), suffix.join("_"))
}

pub fn smt_and(parts: &[String]) -> String {
    match parts.len() {
        0 => "true".to_string(),
        1 => parts[0].clone(),
        _ => format!("(and {})", parts.join(" ")),
    }
}

pub fn smt_or(parts: &[String]) -> String {
    match parts.len() {
        0 => "false".to_string(),
        1 => parts[0].clone(),
        _ => format!("(or {})", parts.join(" ")),
    }
}

fn format_smt_int(n: i64) -> String {
    if n < 0 {
        format!("(- {})", n.unsigned_abs())
    } else {
        n.to_string()
    }
}

pub fn cartesian_slots(scope: usize, arity: usize) -> Vec<Vec<usize>> {
    if arity == 0 {
        return vec![vec![]];
    }
    let mut result = vec![vec![]];
    for _ in 0..arity {
        let mut next = Vec::with_capacity(result.len() * scope);
        for prefix in &result {
            for s in 0..scope {
                let mut row = prefix.clone();
                row.push(s);
                next.push(row);
            }
        }
        result = next;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inverse of [`sanitize`]; only used to prove it is injective by construction.
    fn unsanitize(s: &str) -> Option<String> {
        let mut out = String::new();
        let mut it = s.chars().peekable();
        while let Some(c) = it.next() {
            if c != '$' {
                if c == '_' {
                    return None; // sanitize never emits '_'
                }
                out.push(c);
                continue;
            }
            match it.next()? {
                'u' => out.push('_'),
                '$' => out.push('$'),
                'x' => {
                    let mut hex = String::new();
                    loop {
                        match it.next()? {
                            '$' => break,
                            h => hex.push(h),
                        }
                    }
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                _ => return None,
            }
        }
        Some(out)
    }

    #[test]
    fn sanitize_is_injective_on_the_old_collision_pairs() {
        assert_ne!(sanitize("A.b_c"), sanitize("A_b.c"));
        assert_ne!(sanitize("a_"), sanitize("a$u"));
        assert_ne!(sanitize("a.b"), sanitize("a_b"));
        assert_ne!(sanitize("a-b"), sanitize("a_b"));
        assert_ne!(sanitize("a b"), sanitize("a_b"));
        assert_ne!(sanitize("$u"), sanitize("_"));
    }

    #[test]
    fn sanitize_round_trips_and_is_injective_exhaustively_on_a_small_alphabet() {
        let alphabet = ['a', 'Z', '0', '_', '.', '$', '-', ' ', 'x', 'u', 'é'];
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        let mut frontier = vec![String::new()];
        for _ in 0..4 {
            let mut next = Vec::new();
            for prefix in &frontier {
                for c in alphabet {
                    let mut s = prefix.clone();
                    s.push(c);
                    next.push(s);
                }
            }
            for s in &next {
                let enc = sanitize(s);
                assert!(!enc.contains('_'), "{s:?} -> {enc:?}");
                assert!(
                    enc.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '$')),
                    "{s:?} -> {enc:?} must be a valid SMT simple-symbol fragment"
                );
                assert_eq!(unsanitize(&enc).as_deref(), Some(s.as_str()));
                if let Some(prev) = seen.insert(enc.clone(), s.clone()) {
                    panic!("collision: {prev:?} and {s:?} -> {enc:?}");
                }
            }
            frontier = next;
        }
    }

    #[test]
    fn symbol_helpers_keep_components_separable() {
        // The `_` joining components is never produced by `sanitize`, so splitting is unambiguous.
        let sym = attr_sym("M.A_b", "c_d", 3);
        let parts: Vec<&str> = sym.split('_').collect();
        assert_eq!(parts, ["attr", "M.A$ub", "c$ud", "3"]);
        assert_ne!(attr_sym("M.A", "b_c", 0), attr_sym("M.A_b", "c", 0));
        assert_ne!(rel_sym("R", &[1, 2]), rel_sym("R_1", &[2]));
    }

    #[test]
    fn string_pool_codes_are_sorted_dense_and_deduplicated() {
        let pool = StringPool::from_literals(vec![
            "b".to_string(),
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
        ]);
        assert_eq!(pool.n_literals(), 3);
        assert_eq!(pool.code_of("a"), Some(0));
        assert_eq!(pool.code_of("b"), Some(1));
        assert_eq!(pool.code_of("c"), Some(2));
        assert_eq!(pool.code_of("zzz"), None);
    }

    #[test]
    fn string_pool_domain_is_literals_plus_scope() {
        let empty = StringPool::default();
        assert_eq!(empty.domain_size(4), 4);
        let pool = StringPool::from_literals(vec!["x".to_string(), "y".to_string()]);
        assert_eq!(pool.domain_size(1), 3);
        assert_eq!(pool.domain_size(5), 7);
    }

    #[test]
    fn string_pool_insert_appends_without_renumbering() {
        let mut pool = StringPool::from_literals(vec!["b".to_string(), "a".to_string()]);
        pool.insert("zz");
        pool.insert("a");
        assert_eq!(pool.code_of("a"), Some(0));
        assert_eq!(pool.code_of("b"), Some(1));
        assert_eq!(pool.code_of("zz"), Some(2));
        assert_eq!(pool.n_literals(), 3);
    }

    #[test]
    fn string_pool_decode_is_injective_and_never_aliases_literals() {
        let pool = StringPool::from_literals(vec!["str_3".to_string(), "str_3_".to_string()]);
        assert_eq!(pool.decode(0), "str_3");
        assert_eq!(pool.decode(1), "str_3_");
        let mut seen = BTreeSet::new();
        for code in 0..12 {
            assert!(seen.insert(pool.decode(code)), "code {code} aliased");
        }
        // Equal codes decode equally; fresh codes never decode to a literal.
        assert_eq!(pool.decode(5), pool.decode(5));
        assert_ne!(pool.decode(3), "str_3");
        assert_ne!(pool.decode(3), "str_3_");
    }

    #[test]
    fn cartesian_slots_enumerates_row_major_tuples() {
        assert_eq!(cartesian_slots(3, 0), vec![Vec::<usize>::new()]);
        assert_eq!(cartesian_slots(2, 1), vec![vec![0], vec![1]]);
        assert_eq!(
            cartesian_slots(2, 2),
            vec![vec![0, 0], vec![0, 1], vec![1, 0], vec![1, 1]]
        );
        assert_eq!(cartesian_slots(3, 3).len(), 27);
        assert!(cartesian_slots(0, 2).is_empty());
    }
}
