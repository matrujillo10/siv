//! Objects to Fact IR: entities with their attributes, and the relations resolved among the
//! objects of ONE target (a target is the extraction scope; see the README on `cache_scope`).
//!
//! A reference to an object that is not in the target emits no relation: the host would report a
//! dangling endpoint for every `default` ServiceAccount, built-in role or externally managed
//! Secret. The count of such references is the `unresolved_refs` attribute instead.

use crate::collect::Counts;
use crate::objects::{Body, ContainerInfo, LabelInfo, Obj, WorkloadInfo, object_id};
use serde_json::Value;
use siv_extractor_sdk::{Emitter, ExtractionError};
use std::collections::{BTreeMap, HashMap};

#[derive(Default)]
struct Attrs(BTreeMap<String, Value>);

impl Attrs {
    fn s(mut self, k: &str, v: &str) -> Self {
        self.0.insert(k.to_string(), Value::String(v.to_string()));
        self
    }
    fn b(mut self, k: &str, v: bool) -> Self {
        self.0.insert(k.to_string(), Value::Bool(v));
        self
    }
    fn i(mut self, k: &str, v: i64) -> Self {
        self.0.insert(k.to_string(), Value::from(v));
        self
    }
    fn os(self, k: &str, v: Option<&str>) -> Self {
        match v {
            Some(v) => self.s(k, v),
            None => self,
        }
    }
    fn ob(self, k: &str, v: Option<bool>) -> Self {
        match v {
            Some(v) => self.b(k, v),
            None => self,
        }
    }
    fn oi(self, k: &str, v: Option<i64>) -> Self {
        match v {
            Some(v) => self.i(k, v),
            None => self,
        }
    }
}

/// `(entity type, relation receiver)` for an object: the receiver is the type's short name.
fn type_names(o: &Obj) -> (&'static str, &'static str) {
    match &o.body {
        Body::Workload(_) => ("k8s.Workload", "Workload"),
        Body::Service(_) => ("k8s.Service", "Service"),
        Body::Ingress(_) => ("k8s.Ingress", "Ingress"),
        Body::ConfigMap { .. } => ("k8s.ConfigMap", "ConfigMap"),
        Body::Secret { .. } => ("k8s.Secret", "Secret"),
        Body::NetworkPolicy(_) => ("k8s.NetworkPolicy", "NetworkPolicy"),
        Body::ServiceAccount { .. } => ("k8s.ServiceAccount", "ServiceAccount"),
        Body::Role(_) => ("k8s.Role", "Role"),
        Body::RoleBinding(_) => ("k8s.RoleBinding", "RoleBinding"),
        Body::Hpa(_) => ("k8s.HorizontalPodAutoscaler", "HorizontalPodAutoscaler"),
        Body::Pdb(_) => ("k8s.PodDisruptionBudget", "PodDisruptionBudget"),
        Body::Namespace => ("k8s.Namespace", "Namespace"),
        Body::Other => ("k8s.Object", "Object"),
    }
}

fn common(o: &Obj) -> Attrs {
    Attrs::default()
        .s("name", &o.name)
        .s("kind", &o.kind)
        .s("api_version", &o.api_version)
        .b("cluster_scoped", o.namespace.is_none())
        .os("namespace", o.namespace.as_deref())
}

/// Emits every object of one target and the relations among them.
pub fn emit_target(
    em: &mut Emitter,
    objs: &[Obj],
    counts: &Counts,
    scope_key: &str,
    inventory_file: Option<&str>,
) -> Result<(), ExtractionError> {
    let by_id: HashMap<&str, &Obj> = objs.iter().map(|o| (o.id.as_str(), o)).collect();
    let workloads: Vec<&Obj> = objs
        .iter()
        .filter(|o| matches!(o.body, Body::Workload(_)))
        .collect();
    let ref_to =
        |ns: Option<&str>, kind: &str, name: &str, want: fn(&Body) -> bool| -> Option<&str> {
            by_id
                .get(object_id(ns, kind, name).as_str())
                .filter(|t| want(&t.body))
                .map(|t| t.id.as_str())
        };
    let selected = |ns: &Option<String>, sel: &crate::selector::Selector| -> Vec<String> {
        workloads
            .iter()
            .filter(|w| &w.namespace == ns)
            .filter(|w| {
                let Body::Workload(info) = &w.body else {
                    return false;
                };
                let labels: Vec<(String, String)> = info
                    .pod_labels
                    .iter()
                    .map(|l| (l.key.clone(), l.value.clone()))
                    .collect();
                sel.matches(&labels)
            })
            .map(|w| w.id.clone())
            .collect()
    };

    for o in objs {
        let (ty, recv) = type_names(o);
        let (file, line) = (o.file.as_str(), o.line);
        let rel = |em: &mut Emitter,
                   name: &str,
                   to: Vec<String>,
                   at: usize|
         -> Result<(), ExtractionError> {
            if to.is_empty() {
                return Ok(());
            }
            em.relation(format!("k8s.{recv}.{name}"), o.id.clone(), to, file, at)
        };
        let mut attrs = common(o);
        match &o.body {
            Body::Workload(w) => {
                let mut unresolved = 0;
                let mut sa = Vec::new();
                if let Some(r) = &w.service_account {
                    match ref_to(o.namespace.as_deref(), "ServiceAccount", &r.name, |b| {
                        matches!(b, Body::ServiceAccount { .. })
                    }) {
                        Some(id) => sa.push((id.to_string(), r.line)),
                        None => unresolved += 1,
                    }
                }
                let mut cms = Vec::new();
                for r in &w.config_maps {
                    match ref_to(o.namespace.as_deref(), "ConfigMap", &r.name, |b| {
                        matches!(b, Body::ConfigMap { .. })
                    }) {
                        Some(id) => cms.push((id.to_string(), r.line)),
                        None => unresolved += 1,
                    }
                }
                let mut secrets = Vec::new();
                for r in &w.secrets {
                    match ref_to(o.namespace.as_deref(), "Secret", &r.name, |b| {
                        matches!(b, Body::Secret { .. })
                    }) {
                        Some(id) => secrets.push((id.to_string(), r.line)),
                        None => unresolved += 1,
                    }
                }
                attrs = attrs
                    .oi("replicas", w.replicas)
                    .os("schedule", w.schedule.as_deref())
                    .os(
                        "service_account_name",
                        w.service_account.as_ref().map(|r| r.name.as_str()),
                    )
                    .ob(
                        "automount_service_account_token",
                        w.automount_service_account_token,
                    )
                    .b("host_network", w.host_network)
                    .b("host_pid", w.host_pid)
                    .b("host_ipc", w.host_ipc)
                    .i("host_path_volume_count", w.host_path_volume_count)
                    .i(
                        "container_count",
                        w.containers.iter().filter(|c| !c.init).count() as i64,
                    )
                    .i(
                        "init_container_count",
                        w.containers.iter().filter(|c| c.init).count() as i64,
                    )
                    .i("unresolved_refs", unresolved);
                em.entity(&o.id, ty, attrs.0, file, line)?;
                for (id, at) in sa {
                    rel(em, "uses_service_account", vec![id], at)?;
                }
                for (id, at) in cms {
                    rel(em, "uses_config_map", vec![id], at)?;
                }
                for (id, at) in secrets {
                    rel(em, "uses_secret", vec![id], at)?;
                }
                emit_containers(em, o, w)?;
                emit_labels(em, o, recv, &o.labels, "label", false)?;
                if w.pod_labels_from_template {
                    emit_labels(em, o, recv, &w.pod_labels, "pod-label", true)?;
                }
                continue;
            }
            Body::Service(s) => {
                attrs = attrs
                    .s("type", &s.service_type)
                    .b("has_selector", s.selector.is_some())
                    .i("port_count", s.port_count)
                    .b("headless", s.headless)
                    .os("external_name", s.external_name.as_deref());
                em.entity(&o.id, ty, attrs.0, file, line)?;
                if let Some(sel) = &s.selector {
                    rel(em, "selects", selected(&o.namespace, sel), s.selector_line)?;
                }
            }
            Body::Ingress(i) => {
                let mut to = Vec::new();
                let mut unresolved = 0;
                for r in &i.backends {
                    match ref_to(o.namespace.as_deref(), "Service", &r.name, |b| {
                        matches!(b, Body::Service(_))
                    }) {
                        Some(id) => to.push((id.to_string(), r.line)),
                        None => unresolved += 1,
                    }
                }
                attrs = attrs
                    .os("ingress_class_name", i.class_name.as_deref())
                    .i("tls_count", i.tls_count)
                    .i("rule_count", i.rule_count)
                    .b("has_default_backend", i.has_default_backend)
                    .i("unresolved_refs", unresolved);
                em.entity(&o.id, ty, attrs.0, file, line)?;
                for (id, at) in to {
                    rel(em, "routes_to", vec![id], at)?;
                }
            }
            Body::ConfigMap {
                key_count,
                immutable,
            } => {
                attrs = attrs.i("key_count", *key_count).ob("immutable", *immutable);
                em.entity(&o.id, ty, attrs.0, file, line)?;
            }
            Body::Secret {
                secret_type,
                key_count,
                immutable,
            } => {
                attrs = attrs
                    .s("type", secret_type)
                    .i("key_count", *key_count)
                    .ob("immutable", *immutable);
                em.entity(&o.id, ty, attrs.0, file, line)?;
            }
            Body::NetworkPolicy(n) => {
                attrs = attrs
                    .b("selects_all_pods", n.selector.is_empty())
                    .b("affects_ingress", n.affects_ingress)
                    .b("affects_egress", n.affects_egress)
                    .i("ingress_rule_count", n.ingress_rule_count)
                    .i("egress_rule_count", n.egress_rule_count);
                em.entity(&o.id, ty, attrs.0, file, line)?;
                rel(
                    em,
                    "applies_to",
                    selected(&o.namespace, &n.selector),
                    n.selector_line,
                )?;
            }
            Body::ServiceAccount {
                automount_service_account_token,
            } => {
                attrs = attrs.ob(
                    "automount_service_account_token",
                    *automount_service_account_token,
                );
                em.entity(&o.id, ty, attrs.0, file, line)?;
            }
            Body::Role(r) => {
                attrs = attrs
                    .i("rule_count", r.rule_count)
                    .b("wildcard_verbs", r.wildcard_verbs)
                    .b("wildcard_resources", r.wildcard_resources)
                    .b("wildcard_api_groups", r.wildcard_api_groups)
                    .b("aggregated", r.aggregated);
                em.entity(&o.id, ty, attrs.0, file, line)?;
            }
            Body::RoleBinding(b) => {
                let mut unresolved = 0;
                let role = match b.role_kind.as_str() {
                    "Role" => ref_to(o.namespace.as_deref(), "Role", &b.role_name, |x| {
                        matches!(x, Body::Role(_))
                    }),
                    "ClusterRole" => ref_to(None, "ClusterRole", &b.role_name, |x| {
                        matches!(x, Body::Role(_))
                    }),
                    _ => None,
                };
                if role.is_none() {
                    unresolved += 1;
                }
                let mut sas = Vec::new();
                for s in &b.service_account_subjects {
                    match ref_to(Some(&s.namespace), "ServiceAccount", &s.name, |x| {
                        matches!(x, Body::ServiceAccount { .. })
                    }) {
                        Some(id) => sas.push((id.to_string(), s.line)),
                        None => unresolved += 1,
                    }
                }
                attrs = attrs
                    .s("role_ref_kind", &b.role_kind)
                    .s("role_ref_name", &b.role_name)
                    .i("subject_count", b.subject_count)
                    .i("user_subject_count", b.user_subject_count)
                    .i("group_subject_count", b.group_subject_count)
                    .i(
                        "service_account_subject_count",
                        b.service_account_subjects.len() as i64,
                    )
                    .i("unresolved_refs", unresolved);
                em.entity(&o.id, ty, attrs.0, file, line)?;
                if let Some(id) = role {
                    rel(em, "binds_role", vec![id.to_string()], b.role_line)?;
                }
                for (id, at) in sas {
                    rel(em, "binds_service_account", vec![id], at)?;
                }
            }
            Body::Hpa(h) => {
                let target = ref_to(
                    o.namespace.as_deref(),
                    &h.target_kind,
                    &h.target_name,
                    |x| matches!(x, Body::Workload(_)),
                );
                attrs = attrs
                    .oi("min_replicas", h.min_replicas)
                    .i("max_replicas", h.max_replicas)
                    .s("target_kind", &h.target_kind)
                    .s("target_name", &h.target_name)
                    .i("unresolved_refs", i64::from(target.is_none()));
                em.entity(&o.id, ty, attrs.0, file, line)?;
                if let Some(id) = target {
                    rel(em, "scales", vec![id.to_string()], h.target_line)?;
                }
            }
            Body::Pdb(p) => {
                attrs = attrs
                    .os("min_available", p.min_available.as_deref())
                    .os("max_unavailable", p.max_unavailable.as_deref())
                    .b("has_selector", p.selector.is_some());
                em.entity(&o.id, ty, attrs.0, file, line)?;
                if let Some(sel) = &p.selector {
                    rel(em, "protects", selected(&o.namespace, sel), p.selector_line)?;
                }
            }
            Body::Namespace | Body::Other => {
                em.entity(&o.id, ty, attrs.0, file, line)?;
            }
        }
        emit_labels(em, o, recv, &o.labels, "label", false)?;
    }

    if let Some(file) = inventory_file {
        let attrs = Attrs::default()
            .s("scope", scope_key)
            .i("files", counts.files)
            .i("excluded_files", counts.excluded_files)
            .i("documents", counts.documents)
            .i("objects", objs.len() as i64)
            .i("skipped_empty", counts.skipped_empty)
            .i("skipped_non_k8s", counts.skipped_non_k8s)
            .i("skipped_incomplete", counts.skipped_incomplete)
            .i("skipped_kustomize", counts.skipped_kustomize);
        em.entity(
            format!("k8s:_inventory/{scope_key}"),
            "k8s.Inventory",
            attrs.0,
            file,
            1,
        )?;
    }
    Ok(())
}

fn emit_labels(
    em: &mut Emitter,
    owner: &Obj,
    recv: &str,
    labels: &[LabelInfo],
    segment: &str,
    on_pod_template: bool,
) -> Result<(), ExtractionError> {
    for l in labels {
        let id = format!("{}#{segment}/{}", owner.id, l.key);
        let attrs = Attrs::default()
            .s("key", &l.key)
            .s("value", &l.value)
            .b("on_pod_template", on_pod_template);
        em.entity(&id, "k8s.Label", attrs.0, &owner.file, l.line)?;
        em.relation(
            format!("k8s.{recv}.has_label"),
            owner.id.clone(),
            vec![id],
            &owner.file,
            l.line,
        )?;
    }
    Ok(())
}

fn emit_containers(em: &mut Emitter, owner: &Obj, w: &WorkloadInfo) -> Result<(), ExtractionError> {
    for c in &w.containers {
        let id = format!(
            "{}/{}/{}",
            owner.id,
            if c.init { "init" } else { "container" },
            c.name
        );
        em.entity(
            &id,
            "k8s.Container",
            container_attrs(c).0,
            &owner.file,
            c.line,
        )?;
        em.relation(
            "k8s.Workload.has_container",
            owner.id.clone(),
            vec![id.clone()],
            &owner.file,
            c.line,
        )?;
        for (action, caps) in [("add", &c.caps_add), ("drop", &c.caps_drop)] {
            for cap in caps {
                let cap_id = format!("{id}#cap/{action}/{cap}");
                let attrs = Attrs::default().s("name", cap).s("action", action);
                em.entity(&cap_id, "k8s.Capability", attrs.0, &owner.file, c.line)?;
                em.relation(
                    "k8s.Container.has_capability",
                    id.clone(),
                    vec![cap_id],
                    &owner.file,
                    c.line,
                )?;
            }
        }
    }
    Ok(())
}

fn container_attrs(c: &ContainerInfo) -> Attrs {
    Attrs::default()
        .s("name", &c.name)
        .b("init", c.init)
        .s("image", &c.image)
        .os("image_tag", c.image_ref.tag.as_deref())
        .os("image_digest", c.image_ref.digest.as_deref())
        .b("image_pinned", c.image_ref.pinned())
        .b("image_is_latest", c.image_ref.is_latest())
        .os("image_pull_policy", c.image_pull_policy.as_deref())
        .b("privileged", c.privileged)
        .b("allow_privilege_escalation", c.allow_privilege_escalation)
        .b("read_only_root_filesystem", c.read_only_root_filesystem)
        .b("run_as_non_root", c.run_as_non_root)
        .oi("run_as_user", c.run_as_user)
        .os("seccomp_profile", c.seccomp_profile.as_deref())
        .b("has_cpu_request", c.has_cpu_request)
        .b("has_memory_request", c.has_memory_request)
        .b("has_cpu_limit", c.has_cpu_limit)
        .b("has_memory_limit", c.has_memory_limit)
        .b("has_liveness_probe", c.has_liveness_probe)
        .b("has_readiness_probe", c.has_readiness_probe)
        .b("has_startup_probe", c.has_startup_probe)
        .i("host_port_count", c.host_port_count)
        .i("env_count", c.env_count)
}
