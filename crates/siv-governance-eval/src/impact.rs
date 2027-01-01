//! Each rule owns a sorted set of input edges. Building each graph independently
//! retains disappearing edges without ever traversing a mixed-revision graph.
use crate::snapshot::package_boundary;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use siv_governance::policy::{PolicyCatalog, RuleCatalogEntry};
use siv_ir::{
    ast::{Declaration, QualIdent, UnclassifiedPolicy},
    manifest::BackendExecution,
};
use siv_pkg::LoadedProject;
use siv_process::VerifierPart;
use siv_runner::InputScope;
use siv_runner::formal::FormalEnvironment;
use siv_store::fingerprint::CommandFile;
use siv_store::{dependency_fingerprint, fingerprint_package_dir, sha256_hex};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

pub type Edges = BTreeMap<String, String>;
pub type Graph = BTreeMap<String, Edges>;

pub fn structural<T: Serialize>(item: &T) -> Value {
    fn strip(v: &mut Value) {
        match v {
            Value::Object(fields) => {
                if fields.contains_key("file")
                    && fields.contains_key("offset")
                    && fields.contains_key("line")
                    && fields.contains_key("col")
                {
                    *v = Value::Null;
                    return;
                }
                for item in fields.values_mut() {
                    strip(item);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut v = json!(item);
    strip(&mut v);
    v
}
pub fn hash(v: &impl Serialize) -> String {
    sha256_hex(&serde_json::to_vec(v).expect("structural data is JSON"))
}

pub fn catalog(p: &LoadedProject) -> PolicyCatalog {
    let mut catalog = PolicyCatalog::default();
    for (alias, rs) in &p.rulesets {
        catalog.rulesets.insert(alias.clone());
        for d in rs.files.iter().flat_map(|f| &f.declarations) {
            let (rule, global, opaque) = match d {
                Declaration::Rule(r) => (r.name.as_dotted(), r.invariant.vars.is_empty(), false),
                Declaration::OpaqueRule(r) => (r.name.as_dotted(), false, true),
                _ => continue,
            };
            let mut strict: BTreeSet<_> = rs
                .backends
                .iter()
                .filter(|b| {
                    b.manifest.rule == rule
                        && !matches!(b.manifest.execution, BackendExecution::Declarative)
                })
                .map(|b| b.manifest.id.clone())
                .collect();
            if global || !strict.is_empty() {
                strict.insert("declarative".into());
            }
            if opaque {
                strict.insert("opaque".into());
            }
            catalog.rules.insert(
                rule,
                RuleCatalogEntry {
                    ruleset: Some(alias.clone()),
                    has_declarative: strict.is_empty(),
                    strict_backends: strict,
                },
            );
        }
    }
    catalog
}

pub fn gate_changes(a: &LoadedProject, b: &LoadedProject) -> Result<Value> {
    let mut out = BTreeMap::new();
    // Both packages are already contained by the snapshot loader. Hash the
    // local solver bytes without including the random checkout location.
    let solver = |project: &LoadedProject| {
        project
            .runtime
            .solver
            .project_relative_binary()
            .map(|path| siv_store::hash_file_streaming(&project.root.join(path)))
            .transpose()
    };
    let old = solver(a).context("base solver")?;
    let new = solver(b).context("candidate solver")?;
    if old != new {
        out.insert("solver_executable".to_owned(), json!([old, new]));
    }
    if a.runtime.solver != b.runtime.solver {
        out.insert(
            "solver".to_owned(),
            json!([a.runtime.solver, b.runtime.solver]),
        );
    }
    let rank = |v: &UnclassifiedPolicy| match v {
        UnclassifiedPolicy::Fail => 2,
        UnclassifiedPolicy::Warn => 1,
        UnclassifiedPolicy::Allow => 0,
    };
    // Resolution covers every gate, including pins on a preset's unqualified
    // selector. Compare the same producer identity that projection uses. A
    // spelling change alone does not relax a gate.
    for gate in &a.resolved_binder.unclassified_policies {
        let source = &a.binding_sources.entities[&gate.source_type];
        let next = b.resolved_binder.unclassified_policies.iter().find(|g| {
            let candidate = &b.binding_sources.entities[&g.source_type];
            candidate.extractor_id == source.extractor_id
                && candidate.manual == source.manual
                && candidate.name == source.name
        });
        if next.is_none_or(|g| rank(&g.policy) < rank(&gate.policy)) {
            out.insert(
                format!("unclassified:{}", gate.source_type),
                json!({
                    "source": source,
                    "before": gate.policy,
                    "after": next.map(|g| g.policy),
                    "candidate_selector_source": b.binding_sources.entities.get(&gate.source_type),
                }),
            );
        }
    }
    for (id, c) in &b.runtime.extractors {
        if c.trusted && !a.runtime.extractors.get(id).is_some_and(|old| old.trusted) {
            out.insert(format!("trusted:extractor:{id}"), json!(true));
        }
    }
    for (id, c) in &b.runtime.backends {
        if c.trusted && !a.runtime.backends.get(id).is_some_and(|old| old.trusted) {
            out.insert(format!("trusted:backend:{id}"), json!(true));
        }
    }
    Ok(json!(out))
}

pub fn exception_changes(a: &LoadedProject, b: &LoadedProject) -> BTreeMap<String, Vec<Value>> {
    let declarations = |p: &LoadedProject| {
        p.exceptions
            .iter()
            .flat_map(|es| &es.items)
            .map(|e| {
                let rule = e.rule.as_dotted();
                let v = structural(&(
                    &rule,
                    &e.source_type,
                    &e.source_filter,
                    &e.when,
                    &e.fingerprint,
                ));
                let key = e
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("legacy:{}", hash(&v)));
                (key, (rule, v))
            })
            .collect::<BTreeMap<_, _>>()
    };
    let old = declarations(a);
    let mut changes = BTreeMap::<String, Vec<Value>>::new();
    for (id, (rule, v)) in declarations(b) {
        let previous = old.get(&id).map(|(_, prior)| prior);
        if previous != Some(&v) {
            changes
                .entry(rule)
                .or_default()
                .push(json!({"name":id,"before":previous.map(hash),"after":hash(&v)}));
        }
    }
    changes
}

fn files(root: &Path, dir: &Path, out: &mut Edges) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let e = entry?;
        let path = e.path();
        if e.file_type()?.is_dir() {
            files(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            let digest = if !rel.starts_with("l2/fixtures/")
                && path.extension().is_some_and(|x| x == "siv")
            {
                let f = siv_lang::parse_file(&rel, &fs::read_to_string(&path)?)?;
                hash(&structural(&f.declarations))
            } else {
                sha256_hex(&fs::read(&path)?)
            };
            out.insert(rel, digest);
        }
    }
    Ok(())
}

// Match the host's search order. Only bare tool names resolved through PATH
// may live outside a checkout. Hash bytes, never the temporary checkout prefix.
fn command_inputs(
    env: &FormalEnvironment<'_>,
    package: &Path,
    bound: &Path,
    command: &[String],
    extractor: Option<&str>,
) -> Result<Vec<String>> {
    let (name, args) = command.split_first().context("empty verifier command")?;
    let program = if let Some(id) = extractor {
        let mut policy = siv_process::EnvPolicy::default();
        if let Some(path) = env.path {
            policy = policy.set("PATH", path);
        }
        siv_store::resolve_extractor_program(id, name, env.verification_root, &policy)?
    } else {
        env.resolve_verifier_program(package, name)?
    };
    let local = |file: &Path| -> Result<()> {
        ensure!(
            file.canonicalize()?.starts_with(bound),
            "local command input {} escapes its Git snapshot",
            file.display()
        );
        Ok(())
    };
    if Path::new(name).components().count() > 1 {
        local(&program)?;
    }
    let mut digests = vec![CommandFile::resolved(package, 0, name, &program)?.fingerprint()?];
    let argument = if extractor.is_some() {
        VerifierPart::ExtractorArg(package)
    } else {
        VerifierPart::FormalArg(package)
    };
    for (position, arg) in args.iter().enumerate() {
        let part = argument.resolve(env.verification_root, arg);
        if let Some(file) = CommandFile::from_arg(package, position + 1, arg, part)? {
            local(&file.path)?;
            digests.push(file.fingerprint()?);
        } else if Path::new(arg).is_absolute()
            || Path::new(arg)
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            // An unresolved relative argument will be interpreted from the verifier cwd.
            local(&env.verification_root.join(arg))?;
        }
    }
    Ok(digests)
}

pub fn graph(
    p: &LoadedProject,
    cat: &PolicyCatalog,
    repo: &Path,
    cache: &Path,
    path: Option<&std::ffi::OsStr>,
) -> Result<Graph> {
    let env = FormalEnvironment {
        verification_root: &p.root,
        system_root: &p.root,
        scratch: Some(cache),
        path,
    };
    let mut rules = vec![];
    let mut opaque = vec![];
    for d in p
        .rulesets
        .values()
        .flat_map(|rs| &rs.files)
        .flat_map(|f| &f.declarations)
    {
        match d {
            Declaration::Rule(r) => rules.push(r.clone()),
            Declaration::OpaqueRule(r) => opaque.push(r.clone()),
            _ => {}
        }
    }
    let merged = siv_solver::merge_l1_project(
        &p.type_env,
        &rules,
        &opaque,
        p.ruleset.as_ref(),
        &p.resolved_binder,
        p.exceptions.as_ref(),
    )?;
    let mut extractor_inputs = BTreeMap::new();
    for (alias, rt) in &p.runtime.extractors {
        let Some(e) = p.extractors.get(alias) else {
            continue;
        };
        let mut edges = Edges::new();
        let code = fingerprint_package_dir(&e.root, &[])?;
        let deps = dependency_fingerprint(&e.root, &e.manifest.extractor.dependencies)?;
        let bound = package_boundary(&e.root, repo, cache)?;
        let program = command_inputs(
            &env,
            &e.root,
            &bound,
            &e.manifest.extractor.command,
            Some(alias),
        )?;
        edges.insert(
            format!("extractor:{alias}"),
            hash(&(code, deps, program, p.deps.extractors.get(alias))),
        );
        edges.insert(format!("runtime:{alias}"), hash(rt));
        let mut fixtures = Edges::new();
        files(&e.root, &e.root.join("l2/fixtures"), &mut fixtures)?;
        // Adding a file to an existing fixture changes its input, even if the
        // expected output and every other file are identical.
        let mut groups = BTreeMap::<_, Edges>::new();
        for (name, h) in fixtures {
            if let Some(id) = name.split('/').nth(2) {
                groups.entry(id.to_owned()).or_default().insert(name, h);
            }
        }
        for (id, entries) in groups {
            edges.insert(format!("fixture:{alias}:{id}"), hash(&entries));
        }
        let schema = siv_store::ExtractorSchema::new(e.schema.clone());
        let mut types: BTreeSet<String> = schema.names().map(str::to_owned).collect();
        // The dependency graph below retains each selector as written (including
        // any producer prefix). Link those spellings to the selected producer
        // even when it emitted no facts in this snapshot.
        for (selector, source) in p
            .binding_sources
            .entities
            .iter()
            .chain(&p.binding_sources.relations)
        {
            if !source.manual && source.alias == *alias {
                types.insert(selector.clone());
            }
        }
        extractor_inputs.insert(alias, (types, edges));
    }
    let mut suites = BTreeMap::new();
    for (alias, rs) in &p.rulesets {
        let mut scenario_files = Edges::new();
        for bucket in ["negative", "mutants", "scenarios"] {
            files(
                &rs.root,
                &rs.root.join("l2").join(bucket),
                &mut scenario_files,
            )?;
        }
        suites.insert(alias, scenario_files);
    }
    let relations: BTreeMap<_, _> = p
        .type_env
        .metamodels
        .values()
        .flat_map(|mm| &mm.relations)
        .map(|r| (r.canonical.clone(), r))
        .collect();
    let mut bindings = BTreeMap::<String, BTreeSet<String>>::new();
    for rb in &p.resolved_binder.relation_bindings {
        let resolve = |name: &str| {
            p.type_env.resolve_relation_by_qual(&QualIdent::new(
                name.split('.').map(String::from).collect(),
                rb.defined_in.clone(),
            ))
        };
        let source = resolve(&rb.source_relation)
            .map(|r| r.canonical)
            .unwrap_or_else(|_| rb.source_relation.clone());
        for target in &rb.targets {
            bindings
                .entry(resolve(target)?.canonical)
                .or_default()
                .insert(source.clone());
        }
    }
    let mut out = Graph::new();
    for usage in p.ruleset.iter().flat_map(|r| &r.uses) {
        let name = usage.rule.as_dotted();
        let alias = cat
            .rules
            .get(&name)
            .and_then(|entry| entry.ruleset.as_ref())
            .ok_or_else(|| anyhow::anyhow!("missing ruleset for active rule {name}"))?;
        let rs = &p.rulesets[alias];
        let edges = out.entry(name.clone()).or_default();
        edges.insert(
            format!("package:{alias}"),
            hash(&(
                p.deps.rulesets.get(alias),
                &rs.manifest.ruleset.metamodel,
                rs.manifest.l2.params.get(&name),
            )),
        );
        for (file, digest) in &suites[alias] {
            edges.insert(format!("scenario:{alias}:{file}"), digest.clone());
        }
        // Permission to freeze future debt is a structural change, even
        // before there is a file. A grant of actual debt is governed separately.
        let signature = &p.type_env.rules[&name];
        edges.insert(
            "baseline_permission".into(),
            hash(&(signature.allow_baseline, &signature.baseline_limit)),
        );
        let scope = if let Some(rule) = merged.rules.iter().find(|r| r.name == name) {
            // The core formula contains all transitive predicate bodies after resolution.
            let ast = rules
                .iter()
                .find(|r| r.name.as_dotted() == name)
                .ok_or_else(|| anyhow::anyhow!("missing rule definition for {name}"))?;
            for predicate in &p.type_env.resolved_rules[&name].called_predicates {
                edges.insert(
                    format!("predicate:{predicate}"),
                    hash(&structural(&p.type_env.predicates[predicate])),
                );
            }
            edges.insert(
                "rule".into(),
                hash(&(
                    &rule.formula,
                    &rule.for_vars,
                    &rule.when_guard,
                    structural(&ast.invariant),
                )),
            );
            edges.insert(
                "parameters".into(),
                hash(&(
                    &rule.params,
                    structural(&usage.args),
                    structural(&ast.params),
                )),
            );
            InputScope::for_rule(rule, &p.type_env)
        } else {
            let mms = &p.type_env.rules[&name].metamodels;
            edges.insert("opaque".into(), hash(mms));
            InputScope::for_metamodels(mms, &p.type_env)
        };
        for backend in rs.backends.iter().filter(|b| b.manifest.rule == name) {
            let cfg = p
                .runtime
                .backends
                .get(&format!("{alias}/{}", backend.manifest.id));
            let extra = match &backend.manifest.execution {
                BackendExecution::Formal { command } => {
                    let bound = package_boundary(&backend.dir, repo, cache)?;
                    command_inputs(&env, &backend.dir, &bound, command, None)?
                }
                BackendExecution::Programmatic { entry } => {
                    let bound = package_boundary(&backend.dir, repo, cache)?;
                    let module = backend.dir.join(entry).canonicalize()?;
                    ensure!(
                        module.starts_with(bound),
                        "backend module escapes its Git snapshot"
                    );
                    vec![siv_store::hash_file_streaming(&module)?]
                }
                _ => vec![],
            };
            edges.insert(
                format!("backend:{}", backend.manifest.id),
                hash(&(fingerprint_package_dir(&backend.dir, &[])?, cfg, extra)),
            );
        }
        let mut sources = BTreeSet::new();
        // An extractor can emit a metamodel type directly even without a binder.
        sources.extend(scope.types().iter().cloned());
        sources.extend(scope.relations().iter().cloned());
        for (bc, binding) in merged.bound_classes.iter().zip(&p.resolved_binder.bindings) {
            if bc.targets.iter().any(|t| {
                scope
                    .types()
                    .iter()
                    .any(|ty| p.type_env.is_subtype(t, ty) || p.type_env.is_subtype(ty, t))
            }) {
                sources.insert(bc.source_type.clone());
                let v = structural(&(
                    &binding.qualified_name,
                    &binding.source_type,
                    &binding.filter,
                    &bc.targets,
                    binding
                        .exclusions
                        .iter()
                        .map(|e| &e.exclude_where)
                        .collect::<Vec<_>>(),
                ));
                edges.insert(format!("binding:{}:{}", bc.source_type, hash(&v)), hash(&v));
            }
        }
        // The solver omits raw sources. Follow the same relation implications
        // as the runtime projector, in reverse from every relation read by the rule.
        let mut pending = scope.relations().clone();
        let mut seen = BTreeSet::new();
        while let Some(target) = pending.pop_first() {
            if !seen.insert(target.clone()) {
                continue;
            }
            sources.insert(target.clone());
            if let Some(info) = relations.get(&target) {
                // Projection also accepts a unique Receiver.relation spelling.
                if let Some((_, short)) = target.split_once('.') {
                    sources.insert(short.to_owned());
                }
                edges.insert(
                    format!("relation:{target}"),
                    hash(&(&info.receiver, &info.params)),
                );
            }
            for source in bindings.get(&target).into_iter().flatten() {
                edges.insert(
                    format!("binding:relation:{source}->{target}"),
                    hash(&(source, &target)),
                );
                pending.insert(source.clone());
            }
        }
        for selector in &sources {
            if let Some(alias) = p.runtime.binding_sources.get(selector) {
                edges.insert(format!("binding:producer:{selector}"), hash(alias));
            }
        }
        for ty in scope.types() {
            let attrs = scope
                .attrs_of(ty)
                .into_iter()
                .flatten()
                .map(|attr| {
                    let info = p
                        .type_env
                        .field_info(ty, attr)
                        .map(|f| (f.ty.to_string(), f.optional));
                    (attr, info)
                })
                .collect::<Vec<_>>();
            let enums = p
                .type_env
                .enums
                .iter()
                .filter(|(k, _)| {
                    attrs
                        .iter()
                        .any(|(_, f)| f.as_ref().is_some_and(|(t, _)| t.contains(k.as_str())))
                })
                .collect::<BTreeMap<_, _>>();
            edges.insert(
                format!("type:{ty}"),
                hash(&(
                    p.type_env.root_entity.get(ty),
                    p.type_env.subset_parent.get(ty),
                    attrs,
                    enums,
                )),
            );
        }
        for (alias, (types, inputs)) in &extractor_inputs {
            if types.is_empty()
                || sources.is_empty()
                || sources.iter().any(|s| {
                    types.contains(s)
                        || !s.contains('.')
                        || types.iter().any(|ty| p.type_env.is_subtype(ty, s))
                })
            {
                if types.is_empty() {
                    edges.insert(format!("unknown-schema:{alias}"), "conservative".into());
                }
                edges.extend(inputs.clone());
            }
        }
    }
    Ok(out)
}

pub fn diff(a: Option<&Edges>, b: Option<&Edges>) -> BTreeMap<String, Value> {
    let empty = Edges::new();
    let (a, b) = (a.unwrap_or(&empty), b.unwrap_or(&empty));
    a.keys()
        .chain(b.keys())
        .filter(|k| a.get(*k) != b.get(*k))
        .map(|key| (key.clone(), json!({"before":a.get(key),"after":b.get(key)})))
        .collect()
}
