//! Kubernetes objects as the extractor models them: one `Obj` per manifest object, read
//! strictly from the parsed YAML (see [`crate::read`]). Nothing here emits facts.
//!
//! Secrets are read for their key *count* only: no `data` / `stringData` value is ever turned
//! into a string, kept, or emitted. Container `env[].value`, `command` and `args` are not read.

use crate::image::ImageRef;
use crate::options::is_valid_namespace;
use crate::read::Reader;
use crate::selector::Selector;
use crate::yaml::{Node, Value};
use siv_extractor_sdk::ExtractionError;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// The namespace slot of a cluster-scoped object's ID: `k8s:_cluster/<kind>/<name>`.
/// A namespace name is a DNS label, so it can never be `_cluster`.
pub const CLUSTER_NS: &str = "_cluster";

/// Kinds that are cluster-scoped in every Kubernetes cluster.
pub const BUILTIN_CLUSTER_KINDS: &[&str] = &[
    "APIService",
    "CSIDriver",
    "CSINode",
    "CertificateSigningRequest",
    "ClusterRole",
    "ClusterRoleBinding",
    "ClusterTrustBundle",
    "ComponentStatus",
    "CustomResourceDefinition",
    "DeviceClass",
    "FlowSchema",
    "IPAddress",
    "IngressClass",
    "MutatingAdmissionPolicy",
    "MutatingAdmissionPolicyBinding",
    "MutatingWebhookConfiguration",
    "Namespace",
    "Node",
    "PersistentVolume",
    "PodSecurityPolicy",
    "PriorityClass",
    "PriorityLevelConfiguration",
    "ResourceSlice",
    "RuntimeClass",
    "ServiceCIDR",
    "StorageClass",
    "StorageVersionMigration",
    "ValidatingAdmissionPolicy",
    "ValidatingAdmissionPolicyBinding",
    "ValidatingWebhookConfiguration",
    "VolumeAttachment",
    "VolumeAttributesClass",
];

#[derive(Debug, Clone)]
pub struct LabelInfo {
    pub key: String,
    pub value: String,
    pub line: usize,
}

/// A by-name reference to another object, with the line of the reference.
#[derive(Debug, Clone)]
pub struct Ref {
    pub name: String,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct ContainerInfo {
    pub name: String,
    pub init: bool,
    pub line: usize,
    pub image: String,
    pub image_ref: ImageRef,
    pub image_pull_policy: Option<String>,
    pub privileged: bool,
    pub allow_privilege_escalation: bool,
    pub read_only_root_filesystem: bool,
    pub run_as_non_root: bool,
    pub run_as_user: Option<i64>,
    pub seccomp_profile: Option<String>,
    pub caps_add: Vec<String>,
    pub caps_drop: Vec<String>,
    pub has_cpu_request: bool,
    pub has_memory_request: bool,
    pub has_cpu_limit: bool,
    pub has_memory_limit: bool,
    pub has_liveness_probe: bool,
    pub has_readiness_probe: bool,
    pub has_startup_probe: bool,
    pub host_port_count: i64,
    pub env_count: i64,
}

#[derive(Debug, Clone)]
pub struct WorkloadInfo {
    pub replicas: Option<i64>,
    pub schedule: Option<String>,
    pub service_account: Option<Ref>,
    pub automount_service_account_token: Option<bool>,
    pub host_network: bool,
    pub host_pid: bool,
    pub host_ipc: bool,
    pub host_path_volume_count: i64,
    pub containers: Vec<ContainerInfo>,
    /// Labels of the pods the workload creates (`spec.template.metadata.labels`, or the Pod's
    /// own labels), used for selector matching.
    pub pod_labels: Vec<LabelInfo>,
    /// Whether `pod_labels` come from a pod template (and so are emitted as separate `Label`
    /// entities) rather than being the object's own labels.
    pub pod_labels_from_template: bool,
    pub config_maps: Vec<Ref>,
    pub secrets: Vec<Ref>,
}

#[derive(Debug, Clone)]
pub struct ServiceInfo {
    pub service_type: String,
    pub selector: Option<Selector>,
    pub selector_line: usize,
    pub port_count: i64,
    pub headless: bool,
    pub external_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct IngressInfo {
    pub class_name: Option<String>,
    pub tls_count: i64,
    pub rule_count: i64,
    pub has_default_backend: bool,
    pub backends: Vec<Ref>,
}

#[derive(Debug, Clone)]
pub struct NetworkPolicyInfo {
    pub selector: Selector,
    pub selector_line: usize,
    pub ingress_rule_count: i64,
    pub egress_rule_count: i64,
    pub affects_ingress: bool,
    pub affects_egress: bool,
}

#[derive(Debug, Clone)]
pub struct RoleInfo {
    pub rule_count: i64,
    pub wildcard_verbs: bool,
    pub wildcard_resources: bool,
    pub wildcard_api_groups: bool,
    pub aggregated: bool,
}

#[derive(Debug, Clone)]
pub struct SaSubject {
    pub namespace: String,
    pub name: String,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct RoleBindingInfo {
    pub role_kind: String,
    pub role_name: String,
    pub role_line: usize,
    pub subject_count: i64,
    pub user_subject_count: i64,
    pub group_subject_count: i64,
    pub service_account_subjects: Vec<SaSubject>,
}

#[derive(Debug, Clone)]
pub struct HpaInfo {
    pub min_replicas: Option<i64>,
    pub max_replicas: i64,
    pub target_kind: String,
    pub target_name: String,
    pub target_line: usize,
}

#[derive(Debug, Clone)]
pub struct PdbInfo {
    pub min_available: Option<String>,
    pub max_unavailable: Option<String>,
    pub selector: Option<Selector>,
    pub selector_line: usize,
}

#[derive(Debug, Clone)]
pub enum Body {
    Workload(Box<WorkloadInfo>),
    Service(ServiceInfo),
    Ingress(IngressInfo),
    ConfigMap {
        key_count: i64,
        immutable: Option<bool>,
    },
    Secret {
        secret_type: String,
        key_count: i64,
        immutable: Option<bool>,
    },
    NetworkPolicy(NetworkPolicyInfo),
    ServiceAccount {
        automount_service_account_token: Option<bool>,
    },
    Role(RoleInfo),
    RoleBinding(RoleBindingInfo),
    Hpa(HpaInfo),
    Pdb(PdbInfo),
    Namespace,
    Other,
}

#[derive(Debug, Clone)]
pub struct Obj {
    pub id: String,
    pub kind: String,
    pub api_version: String,
    pub name: String,
    /// `None` for a cluster-scoped object.
    pub namespace: Option<String>,
    pub file: String,
    pub line: usize,
    pub labels: Vec<LabelInfo>,
    pub body: Body,
}

/// `(api_group, kind)` key used for CRD-declared kind scopes (`""` for core `v1`).
pub type GroupKind = (String, String);

pub struct ParseCtx<'a> {
    pub default_namespace: &'a str,
    /// Scope the target itself declares for an `(api_group, kind)` pair (`true`: cluster-scoped),
    /// from its CRDs; it wins over the built-in list.
    pub kind_scope: &'a BTreeMap<GroupKind, bool>,
    /// Extra kinds from the `cluster_scoped_kinds` option to treat as cluster-scoped.
    pub cluster_scoped_kinds: &'a BTreeSet<String>,
}

/// `k8s:<namespace>/<kind>/<name>`; cluster-scoped objects use `_cluster` as namespace.
pub fn object_id(namespace: Option<&str>, kind: &str, name: &str) -> String {
    format!("k8s:{}/{kind}/{name}", namespace.unwrap_or(CLUSTER_NS))
}

fn group_of(api_version: &str) -> &str {
    api_version.split_once('/').map_or("", |(g, _)| g)
}

/// Whether `kind` with this `api_version` is the built-in kind the extractor models (a CRD can
/// define its own `Service` or `Ingress` in another API group).
fn builtin_kind(kind: &str, api_version: &str) -> bool {
    let group = group_of(api_version);
    let groups: &[&str] = match kind {
        "Deployment" | "DaemonSet" => &["apps", "extensions"],
        "StatefulSet" => &["apps"],
        "Job" | "CronJob" => &["batch"],
        "Pod" | "Service" | "ConfigMap" | "Secret" | "ServiceAccount" | "Namespace" => &[""],
        "Ingress" | "NetworkPolicy" => &["networking.k8s.io", "extensions"],
        "Role" | "ClusterRole" | "RoleBinding" | "ClusterRoleBinding" => {
            &["rbac.authorization.k8s.io"]
        }
        "HorizontalPodAutoscaler" => &["autoscaling"],
        "PodDisruptionBudget" => &["policy"],
        _ => return false,
    };
    groups.contains(&group)
}

/// The `(api_group, kind)` a CRD document defines and whether it is cluster-scoped
/// (`spec.scope: Cluster`).
pub fn crd_kind_scope(
    reader: &Reader,
    node: &Node,
) -> Result<Option<(GroupKind, bool)>, ExtractionError> {
    let Some(spec) = reader.opt_map(node, "spec", "spec")? else {
        return Ok(None);
    };
    let group = reader.opt_str(spec, "group", "spec.group")?;
    let scope = reader.opt_str(spec, "scope", "spec.scope")?;
    let kind = match reader.opt_map(spec, "names", "spec.names")? {
        Some(names) => reader.opt_str(names, "kind", "spec.names.kind")?,
        None => None,
    };
    Ok(match (group, scope.as_deref(), kind) {
        (Some(group), Some("Cluster"), Some(kind)) if !group.is_empty() => {
            Some(((group, kind), true))
        }
        (Some(group), Some("Namespaced"), Some(kind)) if !group.is_empty() => {
            Some(((group, kind), false))
        }
        _ => None,
    })
}

pub fn parse_object(
    reader: &Reader,
    node: &Node,
    api_version: String,
    kind: String,
    ctx: &ParseCtx,
) -> Result<Obj, ExtractionError> {
    let metadata = reader
        .opt_map(node, "metadata", "metadata")?
        .ok_or_else(|| reader.err(node.line, format!("{kind} has no metadata")))?;
    let name = match reader.opt_str(metadata, "name", "metadata.name")? {
        Some(n) if !n.is_empty() => n,
        _ => {
            let why = if reader.present(metadata, "generateName") {
                " (an object with only `generateName` has no stable identity)"
            } else {
                ""
            };
            return Err(reader.err(metadata.line, format!("{kind} has no metadata.name{why}")));
        }
    };
    if name.contains('/') {
        return Err(reader.err(
            metadata.line,
            format!("metadata.name {name:?} contains '/'"),
        ));
    }
    let builtin = builtin_kind(&kind, &api_version);
    let group = group_of(&api_version);
    let cluster_scoped = ctx.cluster_scoped_kinds.contains(&kind)
        || ctx
            .kind_scope
            .get(&(group.to_string(), kind.clone()))
            .copied()
            .unwrap_or_else(|| BUILTIN_CLUSTER_KINDS.contains(&kind.as_str()));
    let namespace = if cluster_scoped {
        None
    } else {
        let ns = reader
            .opt_str(metadata, "namespace", "metadata.namespace")?
            .unwrap_or_else(|| ctx.default_namespace.to_string());
        if !is_valid_namespace(&ns) {
            return Err(reader.err(
                metadata.line,
                format!("metadata.namespace {ns:?} is not a valid namespace name"),
            ));
        }
        Some(ns)
    };
    let labels = match reader.opt_map(metadata, "labels", "metadata.labels")? {
        Some(m) => to_labels(reader.string_pairs(m, "metadata.labels")?),
        None => Vec::new(),
    };
    let body = if builtin {
        parse_body(reader, node, &kind, &labels, namespace.as_deref())?
    } else {
        Body::Other
    };
    Ok(Obj {
        id: object_id(namespace.as_deref(), &kind, &name),
        kind,
        api_version,
        name,
        namespace,
        file: reader.file.clone(),
        line: node.line,
        labels,
        body,
    })
}

fn to_labels(pairs: Vec<(String, String, usize)>) -> Vec<LabelInfo> {
    pairs
        .into_iter()
        .map(|(key, value, line)| LabelInfo { key, value, line })
        .collect()
}

fn spec_of<'a>(reader: &Reader, node: &'a Node, kind: &str) -> Result<&'a Node, ExtractionError> {
    reader
        .opt_map(node, "spec", "spec")?
        .ok_or_else(|| reader.err(node.line, format!("{kind} has no spec")))
}

fn parse_body(
    reader: &Reader,
    node: &Node,
    kind: &str,
    labels: &[LabelInfo],
    namespace: Option<&str>,
) -> Result<Body, ExtractionError> {
    match kind {
        "Deployment" | "StatefulSet" | "DaemonSet" | "Job" | "CronJob" | "Pod" => {
            parse_workload(reader, node, kind, labels).map(|w| Body::Workload(Box::new(w)))
        }
        "Service" => parse_service(reader, node).map(Body::Service),
        "Ingress" => parse_ingress(reader, node).map(Body::Ingress),
        "ConfigMap" => {
            let data = key_count(reader, node, "data")?;
            let binary = key_count_excluding(reader, node, "binaryData", node, "data")?;
            Ok(Body::ConfigMap {
                key_count: data + binary,
                immutable: reader.opt_bool(node, "immutable", "immutable")?,
            })
        }
        "Secret" => {
            // Key names are counted, values are never read.
            let data = key_count(reader, node, "data")?;
            let string_data = key_count_excluding(reader, node, "stringData", node, "data")?;
            Ok(Body::Secret {
                secret_type: reader
                    .opt_str(node, "type", "type")?
                    .unwrap_or_else(|| "Opaque".to_string()),
                key_count: data + string_data,
                immutable: reader.opt_bool(node, "immutable", "immutable")?,
            })
        }
        "NetworkPolicy" => parse_network_policy(reader, node).map(Body::NetworkPolicy),
        "ServiceAccount" => Ok(Body::ServiceAccount {
            automount_service_account_token: reader.opt_bool(
                node,
                "automountServiceAccountToken",
                "automountServiceAccountToken",
            )?,
        }),
        "Role" | "ClusterRole" => parse_role(reader, node).map(Body::Role),
        "RoleBinding" | "ClusterRoleBinding" => {
            parse_role_binding(reader, node, namespace).map(Body::RoleBinding)
        }
        "HorizontalPodAutoscaler" => parse_hpa(reader, node).map(Body::Hpa),
        "PodDisruptionBudget" => parse_pdb(reader, node).map(Body::Pdb),
        "Namespace" => Ok(Body::Namespace),
        _ => Ok(Body::Other),
    }
}

/// Number of keys of the mapping `parent[key]` (values are not read).
fn key_count(reader: &Reader, parent: &Node, key: &str) -> Result<i64, ExtractionError> {
    match reader.opt_map(parent, key, key)? {
        Some(Node {
            value: Value::Map(entries),
            ..
        }) => Ok(entries.len() as i64),
        _ => Ok(0),
    }
}

/// Number of keys of `parent[key]` that `other[other_key]` does not already have (a Secret's
/// `stringData` key overrides a `data` key of the same name; count it once).
fn key_count_excluding(
    reader: &Reader,
    parent: &Node,
    key: &str,
    other: &Node,
    other_key: &str,
) -> Result<i64, ExtractionError> {
    let Some(Node {
        value: Value::Map(entries),
        ..
    }) = reader.opt_map(parent, key, key)?
    else {
        return Ok(0);
    };
    let others: HashSet<&str> = match reader.opt_map(other, other_key, other_key)? {
        Some(Node {
            value: Value::Map(o),
            ..
        }) => o.iter().map(|e| e.key.as_str()).collect(),
        _ => HashSet::new(),
    };
    Ok(entries
        .iter()
        .filter(|e| !others.contains(e.key.as_str()))
        .count() as i64)
}

fn push_ref(list: &mut Vec<Ref>, name: String, line: usize) {
    if !list.iter().any(|r| r.name == name) {
        list.push(Ref { name, line });
    }
}

fn parse_workload(
    reader: &Reader,
    node: &Node,
    kind: &str,
    labels: &[LabelInfo],
) -> Result<WorkloadInfo, ExtractionError> {
    let spec = spec_of(reader, node, kind)?;
    let (pod_spec, pod_labels, from_template) = if kind == "Pod" {
        (spec, labels.to_vec(), false)
    } else {
        let template_parent = if kind == "CronJob" {
            let job_template = reader
                .opt_map(spec, "jobTemplate", "spec.jobTemplate")?
                .ok_or_else(|| reader.err(spec.line, "CronJob has no spec.jobTemplate"))?;
            reader
                .opt_map(job_template, "spec", "spec.jobTemplate.spec")?
                .ok_or_else(|| {
                    reader.err(job_template.line, "CronJob has no spec.jobTemplate.spec")
                })?
        } else {
            spec
        };
        let template = reader
            .opt_map(template_parent, "template", "spec.template")?
            .ok_or_else(|| {
                reader.err(
                    template_parent.line,
                    format!("{kind} has no pod template (spec.template)"),
                )
            })?;
        let pod_labels = match reader.opt_map(template, "metadata", "spec.template.metadata")? {
            Some(meta) => match reader.opt_map(meta, "labels", "spec.template.metadata.labels")? {
                Some(m) => to_labels(reader.string_pairs(m, "spec.template.metadata.labels")?),
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        let pod_spec = reader
            .opt_map(template, "spec", "spec.template.spec")?
            .ok_or_else(|| {
                reader.err(
                    template.line,
                    format!("{kind} has no pod spec (spec.template.spec)"),
                )
            })?;
        (pod_spec, pod_labels, true)
    };

    let service_account = match (
        pod_spec.entry("serviceAccountName"),
        pod_spec.entry("serviceAccount"),
    ) {
        (Some(e), _) | (None, Some(e)) if !e.value.is_null() => Some(Ref {
            name: reader.string(&e.value, "serviceAccountName")?,
            line: e.key_line,
        }),
        _ => None,
    };

    let (pod_run_as_non_root, pod_run_as_user, pod_seccomp) =
        match reader.opt_map(pod_spec, "securityContext", "securityContext")? {
            Some(sc) => (
                reader.opt_bool(sc, "runAsNonRoot", "securityContext.runAsNonRoot")?,
                reader.opt_int(sc, "runAsUser", "securityContext.runAsUser")?,
                seccomp_type(reader, sc)?,
            ),
            None => (None, None, None),
        };

    let mut config_maps = Vec::new();
    let mut secrets = Vec::new();
    let defaults = PodDefaults {
        run_as_non_root: pod_run_as_non_root,
        run_as_user: pod_run_as_user,
        seccomp: pod_seccomp,
    };

    let mut containers = Vec::new();
    let regular = reader.opt_seq(pod_spec, "containers", "containers")?;
    if regular.is_empty() {
        return Err(reader.err(pod_spec.line, format!("{kind} pod spec has no containers")));
    }
    for (init, items) in [
        (false, regular),
        (
            true,
            reader.opt_seq(pod_spec, "initContainers", "initContainers")?,
        ),
    ] {
        for c in items {
            let info = parse_container(reader, c, init, &defaults, &mut config_maps, &mut secrets)?;
            if containers
                .iter()
                .any(|x: &ContainerInfo| x.name == info.name)
            {
                return Err(reader.err(
                    c.line,
                    format!(
                        "container name {:?} is used twice in the same pod",
                        info.name
                    ),
                ));
            }
            containers.push(info);
        }
    }

    let mut host_path_volume_count = 0;
    for v in reader.opt_seq(pod_spec, "volumes", "volumes")? {
        let v = reader.expect_map(v, "volumes[]")?;
        if reader.present(v, "hostPath") {
            host_path_volume_count += 1;
        }
        if let Some(cm) = reader.opt_map(v, "configMap", "volume.configMap")?
            && let Some(name) = reader.opt_str(cm, "name", "volume.configMap.name")?
        {
            push_ref(&mut config_maps, name, cm.line);
        }
        if let Some(s) = reader.opt_map(v, "secret", "volume.secret")?
            && let Some(name) = reader.opt_str(s, "secretName", "volume.secret.secretName")?
        {
            push_ref(&mut secrets, name, s.line);
        }
        if let Some(p) = reader.opt_map(v, "projected", "volume.projected")? {
            for src in reader.opt_seq(p, "sources", "volume.projected.sources")? {
                let src = reader.expect_map(src, "volume.projected.sources[]")?;
                if let Some(cm) = reader.opt_map(src, "configMap", "projected.configMap")?
                    && let Some(name) = reader.opt_str(cm, "name", "projected.configMap.name")?
                {
                    push_ref(&mut config_maps, name, cm.line);
                }
                if let Some(s) = reader.opt_map(src, "secret", "projected.secret")?
                    && let Some(name) = reader.opt_str(s, "name", "projected.secret.name")?
                {
                    push_ref(&mut secrets, name, s.line);
                }
            }
        }
    }
    for ips in reader.opt_seq(pod_spec, "imagePullSecrets", "imagePullSecrets")? {
        let ips = reader.expect_map(ips, "imagePullSecrets[]")?;
        if let Some(name) = reader.opt_str(ips, "name", "imagePullSecrets[].name")? {
            push_ref(&mut secrets, name, ips.line);
        }
    }

    let replicas = if matches!(kind, "Deployment" | "StatefulSet") {
        reader.opt_int(spec, "replicas", "spec.replicas")?
    } else {
        None
    };
    let schedule = if kind == "CronJob" {
        reader.opt_str(spec, "schedule", "spec.schedule")?
    } else {
        None
    };
    Ok(WorkloadInfo {
        replicas,
        schedule,
        service_account,
        automount_service_account_token: reader.opt_bool(
            pod_spec,
            "automountServiceAccountToken",
            "automountServiceAccountToken",
        )?,
        host_network: reader
            .opt_bool(pod_spec, "hostNetwork", "hostNetwork")?
            .unwrap_or(false),
        host_pid: reader
            .opt_bool(pod_spec, "hostPID", "hostPID")?
            .unwrap_or(false),
        host_ipc: reader
            .opt_bool(pod_spec, "hostIPC", "hostIPC")?
            .unwrap_or(false),
        host_path_volume_count,
        containers,
        pod_labels,
        pod_labels_from_template: from_template,
        config_maps,
        secrets,
    })
}

struct PodDefaults {
    run_as_non_root: Option<bool>,
    run_as_user: Option<i64>,
    seccomp: Option<String>,
}

fn seccomp_type(reader: &Reader, sc: &Node) -> Result<Option<String>, ExtractionError> {
    match reader.opt_map(sc, "seccompProfile", "securityContext.seccompProfile")? {
        Some(p) => reader.opt_str(p, "type", "securityContext.seccompProfile.type"),
        None => Ok(None),
    }
}

fn has_quantity(
    reader: &Reader,
    resources: Option<&Node>,
    section: &str,
    name: &str,
) -> Result<bool, ExtractionError> {
    let Some(resources) = resources else {
        return Ok(false);
    };
    Ok(
        match reader.opt_map(resources, section, &format!("resources.{section}"))? {
            Some(s) => reader.present(s, name),
            None => false,
        },
    )
}

fn parse_container(
    reader: &Reader,
    c: &Node,
    init: bool,
    defaults: &PodDefaults,
    config_maps: &mut Vec<Ref>,
    secrets: &mut Vec<Ref>,
) -> Result<ContainerInfo, ExtractionError> {
    let c = reader.expect_map(c, "a container")?;
    let name = reader
        .opt_str(c, "name", "container.name")?
        .filter(|n| !n.is_empty())
        .ok_or_else(|| reader.err(c.line, "a container has no name"))?;
    let image = reader
        .opt_str(c, "image", "container.image")?
        .filter(|i| !i.is_empty())
        .ok_or_else(|| reader.err(c.line, format!("container {name:?} has no image")))?;
    let sc = reader.opt_map(c, "securityContext", "container.securityContext")?;
    let (privileged, allow_pe, ro_fs, non_root, user, seccomp, caps_add, caps_drop) = match sc {
        Some(sc) => {
            let caps =
                reader.opt_map(sc, "capabilities", "container.securityContext.capabilities")?;
            let list = |k: &str| -> Result<Vec<String>, ExtractionError> {
                match caps {
                    Some(c) => reader.strings(
                        reader.opt_seq(c, k, &format!("capabilities.{k}"))?,
                        &format!("capabilities.{k}[]"),
                    ),
                    None => Ok(Vec::new()),
                }
            };
            (
                reader.opt_bool(sc, "privileged", "securityContext.privileged")?,
                reader.opt_bool(
                    sc,
                    "allowPrivilegeEscalation",
                    "securityContext.allowPrivilegeEscalation",
                )?,
                reader.opt_bool(
                    sc,
                    "readOnlyRootFilesystem",
                    "securityContext.readOnlyRootFilesystem",
                )?,
                reader.opt_bool(sc, "runAsNonRoot", "securityContext.runAsNonRoot")?,
                reader.opt_int(sc, "runAsUser", "securityContext.runAsUser")?,
                seccomp_type(reader, sc)?,
                list("add")?,
                list("drop")?,
            )
        }
        None => (None, None, None, None, None, None, Vec::new(), Vec::new()),
    };
    let privileged = privileged.unwrap_or(false);
    let resources = reader.opt_map(c, "resources", "container.resources")?;

    let mut host_port_count = 0;
    for p in reader.opt_seq(c, "ports", "container.ports")? {
        let p = reader.expect_map(p, "ports[]")?;
        if reader
            .opt_int(p, "hostPort", "ports[].hostPort")?
            .is_some_and(|h| h > 0)
        {
            host_port_count += 1;
        }
    }
    let env = reader.opt_seq(c, "env", "container.env")?;
    for e in env {
        let e = reader.expect_map(e, "env[]")?;
        if let Some(vf) = reader.opt_map(e, "valueFrom", "env[].valueFrom")? {
            if let Some(r) =
                reader.opt_map(vf, "configMapKeyRef", "env[].valueFrom.configMapKeyRef")?
                && let Some(n) = reader.opt_str(r, "name", "configMapKeyRef.name")?
            {
                push_ref(config_maps, n, r.line);
            }
            if let Some(r) = reader.opt_map(vf, "secretKeyRef", "env[].valueFrom.secretKeyRef")?
                && let Some(n) = reader.opt_str(r, "name", "secretKeyRef.name")?
            {
                push_ref(secrets, n, r.line);
            }
        }
    }
    for ef in reader.opt_seq(c, "envFrom", "container.envFrom")? {
        let ef = reader.expect_map(ef, "envFrom[]")?;
        if let Some(r) = reader.opt_map(ef, "configMapRef", "envFrom[].configMapRef")?
            && let Some(n) = reader.opt_str(r, "name", "configMapRef.name")?
        {
            push_ref(config_maps, n, r.line);
        }
        if let Some(r) = reader.opt_map(ef, "secretRef", "envFrom[].secretRef")?
            && let Some(n) = reader.opt_str(r, "name", "secretRef.name")?
        {
            push_ref(secrets, n, r.line);
        }
    }

    let image_ref = ImageRef::parse(&image);
    Ok(ContainerInfo {
        name,
        init,
        line: c.line,
        image,
        image_ref,
        image_pull_policy: reader.opt_str(c, "imagePullPolicy", "container.imagePullPolicy")?,
        privileged,
        // Kubernetes allows privilege escalation unless told otherwise (and always when
        // privileged), so an unset field is `true`.
        allow_privilege_escalation: privileged || allow_pe.unwrap_or(true),
        read_only_root_filesystem: ro_fs.unwrap_or(false),
        // The container's own setting overrides the pod's.
        run_as_non_root: non_root.or(defaults.run_as_non_root).unwrap_or(false),
        run_as_user: user.or(defaults.run_as_user),
        seccomp_profile: seccomp.or_else(|| defaults.seccomp.clone()),
        caps_add,
        caps_drop,
        has_cpu_request: has_quantity(reader, resources, "requests", "cpu")?,
        has_memory_request: has_quantity(reader, resources, "requests", "memory")?,
        has_cpu_limit: has_quantity(reader, resources, "limits", "cpu")?,
        has_memory_limit: has_quantity(reader, resources, "limits", "memory")?,
        has_liveness_probe: reader.present(c, "livenessProbe"),
        has_readiness_probe: reader.present(c, "readinessProbe"),
        has_startup_probe: reader.present(c, "startupProbe"),
        host_port_count,
        env_count: env.len() as i64,
    })
}

fn parse_service(reader: &Reader, node: &Node) -> Result<ServiceInfo, ExtractionError> {
    let spec = spec_of(reader, node, "Service")?;
    let (selector, selector_line) = match spec.entry("selector") {
        Some(e) if !e.value.is_null() => {
            let pairs = reader.string_pairs(&e.value, "spec.selector")?;
            if pairs.is_empty() {
                (None, e.key_line)
            } else {
                (Some(Selector::from_pairs(&pairs)), e.key_line)
            }
        }
        _ => (None, spec.line),
    };
    Ok(ServiceInfo {
        service_type: reader
            .opt_str(spec, "type", "spec.type")?
            .unwrap_or_else(|| "ClusterIP".to_string()),
        selector,
        selector_line,
        port_count: reader.opt_seq(spec, "ports", "spec.ports")?.len() as i64,
        headless: reader
            .opt_str(spec, "clusterIP", "spec.clusterIP")?
            .as_deref()
            == Some("None"),
        external_name: reader.opt_str(spec, "externalName", "spec.externalName")?,
    })
}

/// The service a backend points at, for both `networking.k8s.io/v1` (`service.name`) and the
/// older `serviceName`.
fn backend_service(reader: &Reader, backend: &Node) -> Result<Option<Ref>, ExtractionError> {
    if let Some(svc) = reader.opt_map(backend, "service", "backend.service")? {
        return Ok(reader
            .opt_str(svc, "name", "backend.service.name")?
            .map(|name| Ref {
                name,
                line: svc.line,
            }));
    }
    Ok(reader
        .opt_str(backend, "serviceName", "backend.serviceName")?
        .map(|name| Ref {
            name,
            line: backend.line,
        }))
}

fn parse_ingress(reader: &Reader, node: &Node) -> Result<IngressInfo, ExtractionError> {
    let spec = spec_of(reader, node, "Ingress")?;
    let mut backends: Vec<Ref> = Vec::new();
    let mut default_backend = false;
    for key in ["defaultBackend", "backend"] {
        if let Some(b) = reader.opt_map(spec, key, &format!("spec.{key}"))? {
            default_backend = true;
            if let Some(r) = backend_service(reader, b)? {
                push_ref(&mut backends, r.name, r.line);
            }
        }
    }
    let rules = reader.opt_seq(spec, "rules", "spec.rules")?;
    for rule in rules {
        let rule = reader.expect_map(rule, "rules[]")?;
        if let Some(http) = reader.opt_map(rule, "http", "rules[].http")? {
            for path in reader.opt_seq(http, "paths", "rules[].http.paths")? {
                let path = reader.expect_map(path, "rules[].http.paths[]")?;
                if let Some(b) = reader.opt_map(path, "backend", "paths[].backend")?
                    && let Some(r) = backend_service(reader, b)?
                {
                    push_ref(&mut backends, r.name, r.line);
                }
            }
        }
    }
    Ok(IngressInfo {
        class_name: reader.opt_str(spec, "ingressClassName", "spec.ingressClassName")?,
        tls_count: reader.opt_seq(spec, "tls", "spec.tls")?.len() as i64,
        rule_count: rules.len() as i64,
        has_default_backend: default_backend,
        backends,
    })
}

fn parse_network_policy(
    reader: &Reader,
    node: &Node,
) -> Result<NetworkPolicyInfo, ExtractionError> {
    let spec = spec_of(reader, node, "NetworkPolicy")?;
    let pod_selector = reader
        .opt_map(spec, "podSelector", "spec.podSelector")?
        .ok_or_else(|| {
            reader.err(
                spec.line,
                "NetworkPolicy has no spec.podSelector (use `{}` to select every pod)",
            )
        })?;
    let selector = Selector::parse(reader, pod_selector, "spec.podSelector")?;
    let policy_types = reader.strings(
        reader.opt_seq(spec, "policyTypes", "spec.policyTypes")?,
        "spec.policyTypes[]",
    )?;
    let ingress = reader.opt_seq(spec, "ingress", "spec.ingress")?;
    let egress = reader.opt_seq(spec, "egress", "spec.egress")?;
    let has_types = !policy_types.is_empty();
    Ok(NetworkPolicyInfo {
        selector,
        selector_line: pod_selector.line,
        ingress_rule_count: ingress.len() as i64,
        egress_rule_count: egress.len() as i64,
        // Without `policyTypes`, Kubernetes always applies Ingress, and Egress only when the
        // policy has egress rules.
        affects_ingress: !has_types || policy_types.iter().any(|t| t == "Ingress"),
        affects_egress: if has_types {
            policy_types.iter().any(|t| t == "Egress")
        } else {
            reader.present(spec, "egress")
        },
    })
}

fn parse_role(reader: &Reader, node: &Node) -> Result<RoleInfo, ExtractionError> {
    let rules = reader.opt_seq(node, "rules", "rules")?;
    let (mut verbs, mut resources, mut groups) = (false, false, false);
    for r in rules {
        let r = reader.expect_map(r, "rules[]")?;
        let star = |key: &str| -> Result<bool, ExtractionError> {
            Ok(reader
                .strings(
                    reader.opt_seq(r, key, &format!("rules[].{key}"))?,
                    &format!("rules[].{key}[]"),
                )?
                .iter()
                .any(|s| s == "*"))
        };
        verbs |= star("verbs")?;
        resources |= star("resources")?;
        groups |= star("apiGroups")?;
    }
    Ok(RoleInfo {
        rule_count: rules.len() as i64,
        wildcard_verbs: verbs,
        wildcard_resources: resources,
        wildcard_api_groups: groups,
        aggregated: reader.present(node, "aggregationRule"),
    })
}

fn parse_role_binding(
    reader: &Reader,
    node: &Node,
    namespace: Option<&str>,
) -> Result<RoleBindingInfo, ExtractionError> {
    let role_ref = reader
        .opt_map(node, "roleRef", "roleRef")?
        .ok_or_else(|| reader.err(node.line, "binding has no roleRef"))?;
    let need = |k: &str| {
        reader
            .opt_str(role_ref, k, &format!("roleRef.{k}"))?
            .filter(|s| !s.is_empty())
            .ok_or_else(|| reader.err(role_ref.line, format!("roleRef.{k} is required")))
    };
    let (mut users, mut groups) = (0, 0);
    let mut sas = Vec::new();
    let subjects = reader.opt_seq(node, "subjects", "subjects")?;
    for s in subjects {
        let kind = reader
            .opt_str(s, "kind", "subjects[].kind")?
            .ok_or_else(|| reader.err(s.line, "a subject has no kind"))?;
        let name = reader
            .opt_str(s, "name", "subjects[].name")?
            .ok_or_else(|| reader.err(s.line, "a subject has no name"))?;
        match kind.as_str() {
            "User" => users += 1,
            "Group" => groups += 1,
            "ServiceAccount" => {
                // A RoleBinding's ServiceAccount subject without a namespace is the binding's.
                let ns = match reader.opt_str(s, "namespace", "subjects[].namespace")? {
                    Some(ns) => {
                        if !is_valid_namespace(&ns) {
                            return Err(reader.err(
                                s.line,
                                format!(
                                    "subjects[].namespace {ns:?} is not a valid namespace name"
                                ),
                            ));
                        }
                        ns
                    }
                    None => namespace.map(str::to_string).ok_or_else(|| {
                        reader.err(
                            s.line,
                            "a ServiceAccount subject of a ClusterRoleBinding needs a namespace",
                        )
                    })?,
                };
                sas.push(SaSubject {
                    namespace: ns,
                    name,
                    line: s.line,
                });
            }
            other => {
                return Err(reader.err(
                    s.line,
                    format!("subject kind {other:?} is not one of User, Group, ServiceAccount"),
                ));
            }
        }
    }
    Ok(RoleBindingInfo {
        role_kind: need("kind")?,
        role_name: need("name")?,
        role_line: role_ref.line,
        subject_count: subjects.len() as i64,
        user_subject_count: users,
        group_subject_count: groups,
        service_account_subjects: sas,
    })
}

fn parse_hpa(reader: &Reader, node: &Node) -> Result<HpaInfo, ExtractionError> {
    let spec = spec_of(reader, node, "HorizontalPodAutoscaler")?;
    let target = reader
        .opt_map(spec, "scaleTargetRef", "spec.scaleTargetRef")?
        .ok_or_else(|| {
            reader.err(
                spec.line,
                "HorizontalPodAutoscaler has no spec.scaleTargetRef",
            )
        })?;
    let need = |k: &str| {
        reader
            .opt_str(target, k, &format!("scaleTargetRef.{k}"))?
            .filter(|s| !s.is_empty())
            .ok_or_else(|| reader.err(target.line, format!("scaleTargetRef.{k} is required")))
    };
    Ok(HpaInfo {
        min_replicas: reader.opt_int(spec, "minReplicas", "spec.minReplicas")?,
        max_replicas: reader
            .opt_int(spec, "maxReplicas", "spec.maxReplicas")?
            .ok_or_else(|| {
                reader.err(spec.line, "HorizontalPodAutoscaler has no spec.maxReplicas")
            })?,
        target_kind: need("kind")?,
        target_name: need("name")?,
        target_line: target.line,
    })
}

/// `minAvailable` / `maxUnavailable`: an integer or a percentage string, kept as text.
fn int_or_string(
    reader: &Reader,
    parent: &Node,
    key: &str,
) -> Result<Option<String>, ExtractionError> {
    match parent.get(key) {
        None => Ok(None),
        Some(n) if n.is_null() => Ok(None),
        Some(Node {
            value: Value::Int(i),
            ..
        }) => Ok(Some(i.to_string())),
        Some(n) => reader.string(n, &format!("spec.{key}")).map(Some),
    }
}

fn parse_pdb(reader: &Reader, node: &Node) -> Result<PdbInfo, ExtractionError> {
    let spec = spec_of(reader, node, "PodDisruptionBudget")?;
    let (selector, line) = match reader.opt_map(spec, "selector", "spec.selector")? {
        Some(s) => (Some(Selector::parse(reader, s, "spec.selector")?), s.line),
        None => (None, spec.line),
    };
    Ok(PdbInfo {
        min_available: int_or_string(reader, spec, "minAvailable")?,
        max_unavailable: int_or_string(reader, spec, "maxUnavailable")?,
        selector,
        selector_line: line,
    })
}
