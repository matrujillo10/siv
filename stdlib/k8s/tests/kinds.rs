//! One test per kind and attribute family: what the extractor emits for well-formed manifests.

mod common;
use common::*;
use serde_json::json;

fn wl(kind: &str, extra_spec: &str) -> String {
    format!(
        "apiVersion: apps/v1\nkind: {kind}\nmetadata: {{name: x, namespace: ns}}\nspec:\n{extra_spec}  template:\n    metadata:\n      labels: {{a: b}}\n    spec:\n      containers:\n        - {{name: c, image: i:1}}\n"
    )
}

#[test]
fn workload_kinds_share_one_type_and_keep_their_own_kind() {
    for (kind, api, spec, replicas) in [
        ("Deployment", "apps/v1", "  replicas: 4\n", Some(4)),
        ("StatefulSet", "apps/v1", "  replicas: 2\n", Some(2)),
        ("DaemonSet", "apps/v1", "", None),
        ("Job", "batch/v1", "", None),
    ] {
        let y = wl(kind, spec).replace("apps/v1", api);
        let out = run_one(&format!("wl-{kind}"), &y);
        out.ok();
        let id = format!("k8s:ns/{kind}/x");
        assert_eq!(out.entity(&id)["type"], "k8s.Workload", "{kind}");
        let a = out.attrs(&id);
        assert_eq!(a["kind"], kind);
        assert_eq!(a["namespace"], "ns");
        assert_eq!(a["cluster_scoped"], false);
        assert_eq!(
            a.get("replicas").and_then(|v| v.as_i64()),
            replicas,
            "{kind}"
        );
        assert_eq!(a["container_count"], 1);
        assert_eq!(a["init_container_count"], 0);
    }
}

#[test]
fn cronjob_and_pod_locate_their_pod_spec() {
    let out = run_one(
        "cron-pod",
        "apiVersion: batch/v1\nkind: CronJob\nmetadata: {name: nightly}\nspec:\n  schedule: '0 3 * * *'\n  jobTemplate:\n    spec:\n      template:\n        metadata: {labels: {job: n}}\n        spec:\n          containers: [{name: c, image: i}]\n---\napiVersion: v1\nkind: Pod\nmetadata: {name: p, labels: {role: debug}}\nspec:\n  hostNetwork: true\n  hostPID: true\n  hostIPC: true\n  containers: [{name: c, image: i}]\n",
    );
    out.ok();
    let a = out.attrs("k8s:default/CronJob/nightly");
    assert_eq!(a["schedule"], "0 3 * * *");
    assert!(out.has_entity("k8s:default/CronJob/nightly/container/c"));
    assert!(out.has_entity("k8s:default/CronJob/nightly#pod-label/job"));
    let p = out.attrs("k8s:default/Pod/p");
    assert_eq!(
        (
            p["host_network"].as_bool(),
            p["host_pid"].as_bool(),
            p["host_ipc"].as_bool()
        ),
        (Some(true), Some(true), Some(true))
    );
    // A Pod's own labels are its pod labels: emitted once, not twice.
    assert!(out.has_entity("k8s:default/Pod/p#label/role"));
    assert!(!out.has_entity("k8s:default/Pod/p#pod-label/role"));
}

#[test]
fn container_security_attributes_use_kubernetes_defaults_and_pod_inheritance() {
    let out = run_one(
        "container-sec",
        "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d}\nspec:\n  template:\n    spec:\n      securityContext:\n        runAsNonRoot: true\n        runAsUser: 1000\n        seccompProfile: {type: RuntimeDefault}\n      containers:\n        - name: bare\n          image: i:1\n        - name: hardened\n          image: i:2\n          securityContext:\n            privileged: false\n            allowPrivilegeEscalation: false\n            readOnlyRootFilesystem: true\n            runAsNonRoot: false\n            runAsUser: 0\n            seccompProfile: {type: Unconfined}\n            capabilities: {drop: [ALL], add: [NET_BIND_SERVICE, SYS_TIME]}\n        - name: priv\n          image: i:3\n          securityContext: {privileged: true, allowPrivilegeEscalation: false}\n",
    );
    out.ok();
    let bare = out.attrs("k8s:default/Deployment/d/container/bare");
    assert_eq!(bare["privileged"], false);
    assert_eq!(
        bare["allow_privilege_escalation"], true,
        "unset means allowed"
    );
    assert_eq!(bare["read_only_root_filesystem"], false);
    assert_eq!(bare["run_as_non_root"], true, "inherited from the pod");
    assert_eq!(bare["run_as_user"], 1000);
    assert_eq!(bare["seccomp_profile"], "RuntimeDefault");
    let h = out.attrs("k8s:default/Deployment/d/container/hardened");
    assert_eq!(h["allow_privilege_escalation"], false);
    assert_eq!(h["read_only_root_filesystem"], true);
    assert_eq!(
        h["run_as_non_root"], false,
        "the container overrides the pod"
    );
    assert_eq!(h["run_as_user"], 0);
    assert_eq!(h["seccomp_profile"], "Unconfined");
    let id = "k8s:default/Deployment/d/container/hardened";
    assert_eq!(out.rel("k8s.Container.has_capability", id).len(), 3);
    assert_eq!(out.attrs(&format!("{id}#cap/drop/ALL"))["action"], "drop");
    assert_eq!(
        out.attrs(&format!("{id}#cap/add/SYS_TIME"))["name"],
        "SYS_TIME"
    );
    let p = out.attrs("k8s:default/Deployment/d/container/priv");
    assert_eq!(p["privileged"], true);
    assert_eq!(
        p["allow_privilege_escalation"], true,
        "privileged forces escalation"
    );
}

#[test]
fn container_images_resources_probes_ports() {
    let out = run_one(
        "container-misc",
        "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d}\nspec:\n  template:\n    spec:\n      initContainers:\n        - {name: init, image: 'reg:5000/a/b@sha256:abc'}\n      containers:\n        - name: a\n          image: nginx\n          imagePullPolicy: IfNotPresent\n          resources:\n            requests: {cpu: 100m}\n            limits: {memory: 1Gi}\n          livenessProbe: {tcpSocket: {port: 80}}\n          startupProbe: {tcpSocket: {port: 80}}\n          ports: [{containerPort: 80, hostPort: 8080}, {containerPort: 81}]\n          env: [{name: A, value: secret-literal}, {name: B, value: x}]\n        - name: b\n          image: nginx:1.25@sha256:def\n          resources: {}\n",
    );
    out.ok();
    let a = out.attrs("k8s:default/Deployment/d/container/a");
    assert_eq!(a["image"], "nginx");
    assert_eq!(a["image_is_latest"], true);
    assert_eq!(a["image_pinned"], false);
    assert!(a.get("image_tag").is_none() && a.get("image_digest").is_none());
    assert_eq!(a["image_pull_policy"], "IfNotPresent");
    assert_eq!(
        (
            a["has_cpu_request"].as_bool(),
            a["has_memory_request"].as_bool(),
            a["has_cpu_limit"].as_bool(),
            a["has_memory_limit"].as_bool()
        ),
        (Some(true), Some(false), Some(false), Some(true))
    );
    assert_eq!(
        (
            a["has_liveness_probe"].as_bool(),
            a["has_readiness_probe"].as_bool(),
            a["has_startup_probe"].as_bool()
        ),
        (Some(true), Some(false), Some(true))
    );
    assert_eq!(a["host_port_count"], 1);
    assert_eq!(a["env_count"], 2);
    let b = out.attrs("k8s:default/Deployment/d/container/b");
    assert_eq!(
        (b["image_pinned"].as_bool(), b["image_is_latest"].as_bool()),
        (Some(true), Some(false))
    );
    assert_eq!(b["image_tag"], "1.25");
    assert_eq!(b["has_cpu_request"], false);
    let i = out.attrs("k8s:default/Deployment/d/init/init");
    assert_eq!(i["init"], true);
    assert_eq!(i["image_digest"], "sha256:abc");
    assert_eq!(
        out.attrs("k8s:default/Deployment/d")["init_container_count"],
        1
    );
    assert!(
        !out.stdout.contains("secret-literal"),
        "env values are never emitted"
    );
}

#[test]
fn workload_references_resolve_only_to_objects_in_the_target() {
    let out = run_one(
        "refs",
        "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d, namespace: a}\nspec:\n  template:\n    spec:\n      serviceAccountName: sa\n      automountServiceAccountToken: false\n      imagePullSecrets: [{name: pull}]\n      volumes:\n        - {name: v1, configMap: {name: cm1}}\n        - {name: v2, secret: {secretName: s1}}\n        - name: v3\n          projected:\n            sources: [{configMap: {name: cm2}}, {secret: {name: s2}}]\n        - {name: v4, hostPath: {path: /x}}\n      containers:\n        - name: c\n          image: i:1\n          env:\n            - {name: A, valueFrom: {configMapKeyRef: {name: cm1, key: k}}}\n            - {name: B, valueFrom: {secretKeyRef: {name: s3, key: k}}}\n          envFrom: [{configMapRef: {name: cm3}}]\n---\napiVersion: v1\nkind: ServiceAccount\nmetadata: {name: sa, namespace: a}\n---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: cm1, namespace: a}\n---\napiVersion: v1\nkind: Secret\nmetadata: {name: s1, namespace: a}\n---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: cm2, namespace: other}\n",
    );
    out.ok();
    let d = "k8s:a/Deployment/d";
    assert_eq!(
        out.rel("k8s.Workload.uses_service_account", d),
        ["k8s:a/ServiceAccount/sa"]
    );
    assert_eq!(
        out.rel("k8s.Workload.uses_config_map", d),
        ["k8s:a/ConfigMap/cm1"]
    );
    assert_eq!(out.rel("k8s.Workload.uses_secret", d), ["k8s:a/Secret/s1"]);
    let a = out.attrs(d);
    assert_eq!(a["service_account_name"], "sa");
    assert_eq!(a["automount_service_account_token"], false);
    assert_eq!(a["host_path_volume_count"], 1);
    // pull, cm2 (other namespace), s2, s3, cm3 are not in the target.
    assert_eq!(a["unresolved_refs"], 5);
}

#[test]
fn service_selects_workloads_by_pod_template_labels_in_its_namespace() {
    let out = run_one(
        "service",
        "apiVersion: v1\nkind: Service\nmetadata: {name: s, namespace: a}\nspec:\n  type: LoadBalancer\n  selector: {app: web}\n  ports: [{port: 80}, {port: 443}]\n---\napiVersion: v1\nkind: Service\nmetadata: {name: headless, namespace: a}\nspec: {clusterIP: None, selector: {app: web}}\n---\napiVersion: v1\nkind: Service\nmetadata: {name: ext, namespace: a}\nspec: {type: ExternalName, externalName: db.example.com}\n---\napiVersion: v1\nkind: Service\nmetadata: {name: empty, namespace: a}\nspec: {selector: {}}\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata: {name: web, namespace: a, labels: {app: not-the-pod-label}}\nspec:\n  template:\n    metadata: {labels: {app: web, tier: fe}}\n    spec: {containers: [{name: c, image: i:1}]}\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata: {name: web, namespace: b}\nspec:\n  template:\n    metadata: {labels: {app: web}}\n    spec: {containers: [{name: c, image: i:1}]}\n---\napiVersion: v1\nkind: Pod\nmetadata: {name: p, namespace: a, labels: {app: web}}\nspec: {containers: [{name: c, image: i:1}]}\n",
    );
    out.ok();
    assert_eq!(
        out.rel("k8s.Service.selects", "k8s:a/Service/s"),
        ["k8s:a/Deployment/web", "k8s:a/Pod/p"]
    );
    assert_eq!(
        out.rel("k8s.Service.selects", "k8s:a/Service/headless")
            .len(),
        2
    );
    let s = out.attrs("k8s:a/Service/s");
    assert_eq!(
        (
            s["type"].as_str(),
            s["port_count"].as_i64(),
            s["has_selector"].as_bool(),
            s["headless"].as_bool()
        ),
        (Some("LoadBalancer"), Some(2), Some(true), Some(false))
    );
    assert_eq!(out.attrs("k8s:a/Service/headless")["headless"], true);
    let e = out.attrs("k8s:a/Service/ext");
    assert_eq!(
        (e["has_selector"].as_bool(), e["external_name"].as_str()),
        (Some(false), Some("db.example.com"))
    );
    assert_eq!(out.attrs("k8s:a/Service/empty")["has_selector"], false);
    assert_eq!(
        out.relations_named("k8s.Service.selects"),
        2,
        "no selector, no relation"
    );
}

#[test]
fn ingress_backends_v1_v1beta1_and_default() {
    let out = run_one(
        "ingress",
        "apiVersion: networking.k8s.io/v1\nkind: Ingress\nmetadata: {name: i}\nspec:\n  ingressClassName: nginx\n  tls: [{hosts: [a.example.com], secretName: t}]\n  defaultBackend: {service: {name: fallback, port: {number: 80}}}\n  rules:\n    - host: a.example.com\n      http:\n        paths:\n          - {path: /, pathType: Prefix, backend: {service: {name: web, port: {number: 80}}}}\n          - {path: /gone, pathType: Prefix, backend: {service: {name: gone, port: {name: http}}}}\n          - {path: /res, pathType: Prefix, backend: {resource: {kind: StorageBucket, name: b, apiGroup: x}}}\n---\napiVersion: extensions/v1beta1\nkind: Ingress\nmetadata: {name: old}\nspec:\n  backend: {serviceName: web, servicePort: 80}\n---\napiVersion: v1\nkind: Service\nmetadata: {name: web}\nspec: {selector: {a: b}}\n---\napiVersion: v1\nkind: Service\nmetadata: {name: fallback}\nspec: {selector: {a: b}}\n",
    );
    out.ok();
    let i = "k8s:default/Ingress/i";
    assert_eq!(
        out.rel("k8s.Ingress.routes_to", i),
        ["k8s:default/Service/fallback", "k8s:default/Service/web"]
    );
    let a = out.attrs(i);
    assert_eq!(
        (
            a["ingress_class_name"].as_str(),
            a["tls_count"].as_i64(),
            a["rule_count"].as_i64(),
            a["has_default_backend"].as_bool(),
            a["unresolved_refs"].as_i64()
        ),
        (Some("nginx"), Some(1), Some(1), Some(true), Some(1))
    );
    assert_eq!(
        out.rel("k8s.Ingress.routes_to", "k8s:default/Ingress/old"),
        ["k8s:default/Service/web"]
    );
}

#[test]
fn secrets_expose_counts_never_values() {
    let out = run_one(
        "secret",
        "apiVersion: v1\nkind: Secret\nmetadata: {name: s, annotations: {kubectl.kubernetes.io/last-applied-configuration: 'SHOULD-NOT-APPEAR-ANN'}}\ntype: kubernetes.io/basic-auth\nimmutable: true\ndata: {password: SECRET-B64-VALUE, other: AAAA}\nstringData: {username: plain-secret-user, other: override}\n---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: c}\ndata: {a: config-value-1, b: '2'}\nbinaryData: {z: AAAA, a: dup}\nimmutable: false\n",
    );
    out.ok();
    let s = out.attrs("k8s:default/Secret/s");
    assert_eq!(
        (
            s["type"].as_str(),
            s["key_count"].as_i64(),
            s["immutable"].as_bool()
        ),
        (Some("kubernetes.io/basic-auth"), Some(3), Some(true))
    );
    for leak in [
        "SECRET-B64-VALUE",
        "plain-secret-user",
        "SHOULD-NOT-APPEAR-ANN",
        "override",
        "AAAA",
    ] {
        assert!(!out.stdout.contains(leak), "{leak} leaked: {}", out.stdout);
    }
    let c = out.attrs("k8s:default/ConfigMap/c");
    assert_eq!(
        (c["key_count"].as_i64(), c["immutable"].as_bool()),
        (Some(3), Some(false))
    );
    assert!(!out.stdout.contains("config-value-1"));
    assert_eq!(
        out.attrs("k8s:default/Secret/s")["type"],
        "kubernetes.io/basic-auth"
    );
}

#[test]
fn network_policy_selection_and_policy_types() {
    let out = run_one(
        "netpol",
        "apiVersion: networking.k8s.io/v1\nkind: NetworkPolicy\nmetadata: {name: deny-all}\nspec: {podSelector: {}}\n---\napiVersion: networking.k8s.io/v1\nkind: NetworkPolicy\nmetadata: {name: egress-only}\nspec:\n  podSelector: {matchExpressions: [{key: tier, operator: In, values: [fe]}]}\n  policyTypes: [Egress]\n  egress: [{}]\n---\napiVersion: networking.k8s.io/v1\nkind: NetworkPolicy\nmetadata: {name: implied}\nspec:\n  podSelector: {matchLabels: {app: db}}\n  egress: [{}, {}]\n  ingress: [{}]\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata: {name: fe}\nspec:\n  template:\n    metadata: {labels: {tier: fe}}\n    spec: {containers: [{name: c, image: i:1}]}\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata: {name: db}\nspec:\n  template:\n    metadata: {labels: {app: db}}\n    spec: {containers: [{name: c, image: i:1}]}\n",
    );
    out.ok();
    let d = out.attrs("k8s:default/NetworkPolicy/deny-all");
    assert_eq!(
        (
            d["selects_all_pods"].as_bool(),
            d["affects_ingress"].as_bool(),
            d["affects_egress"].as_bool()
        ),
        (Some(true), Some(true), Some(false))
    );
    assert_eq!(
        out.rel(
            "k8s.NetworkPolicy.applies_to",
            "k8s:default/NetworkPolicy/deny-all"
        )
        .len(),
        2
    );
    let e = out.attrs("k8s:default/NetworkPolicy/egress-only");
    assert_eq!(
        (
            e["affects_ingress"].as_bool(),
            e["affects_egress"].as_bool(),
            e["egress_rule_count"].as_i64()
        ),
        (Some(false), Some(true), Some(1))
    );
    assert_eq!(
        out.rel(
            "k8s.NetworkPolicy.applies_to",
            "k8s:default/NetworkPolicy/egress-only"
        ),
        ["k8s:default/Deployment/fe"]
    );
    let i = out.attrs("k8s:default/NetworkPolicy/implied");
    assert_eq!(
        (
            i["affects_ingress"].as_bool(),
            i["affects_egress"].as_bool(),
            i["ingress_rule_count"].as_i64()
        ),
        (Some(true), Some(true), Some(1))
    );
    assert_eq!(
        out.rel(
            "k8s.NetworkPolicy.applies_to",
            "k8s:default/NetworkPolicy/implied"
        ),
        ["k8s:default/Deployment/db"]
    );
}

#[test]
fn rbac_roles_and_bindings() {
    let out = run_one(
        "rbac",
        "apiVersion: rbac.authorization.k8s.io/v1\nkind: Role\nmetadata: {name: r, namespace: a}\nrules:\n  - {apiGroups: [''], resources: [pods], verbs: [get]}\n  - {apiGroups: [apps], resources: ['*'], verbs: [list]}\n---\napiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRole\nmetadata: {name: agg}\naggregationRule: {clusterRoleSelectors: [{matchLabels: {x: y}}]}\nrules: []\n---\napiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\nmetadata: {name: rb, namespace: a}\nroleRef: {kind: Role, name: r, apiGroup: rbac.authorization.k8s.io}\nsubjects:\n  - {kind: ServiceAccount, name: sa}\n  - {kind: ServiceAccount, name: sa2, namespace: b}\n  - {kind: Group, name: devs}\n---\napiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\nmetadata: {name: to-cluster-role, namespace: a}\nroleRef: {kind: ClusterRole, name: agg, apiGroup: rbac.authorization.k8s.io}\nsubjects: [{kind: User, name: u}]\n---\napiVersion: v1\nkind: ServiceAccount\nmetadata: {name: sa, namespace: a}\n---\napiVersion: v1\nkind: ServiceAccount\nmetadata: {name: sa2, namespace: b}\n",
    );
    out.ok();
    let r = out.attrs("k8s:a/Role/r");
    assert_eq!(
        (
            r["rule_count"].as_i64(),
            r["wildcard_verbs"].as_bool(),
            r["wildcard_resources"].as_bool(),
            r["wildcard_api_groups"].as_bool(),
            r["aggregated"].as_bool()
        ),
        (Some(2), Some(false), Some(true), Some(false), Some(false))
    );
    assert_eq!(
        out.attrs("k8s:_cluster/ClusterRole/agg")["aggregated"],
        true
    );
    let rb = "k8s:a/RoleBinding/rb";
    assert_eq!(out.rel("k8s.RoleBinding.binds_role", rb), ["k8s:a/Role/r"]);
    assert_eq!(
        out.rel("k8s.RoleBinding.binds_service_account", rb),
        ["k8s:a/ServiceAccount/sa", "k8s:b/ServiceAccount/sa2"]
    );
    let a = out.attrs(rb);
    assert_eq!(
        (
            a["subject_count"].as_i64(),
            a["group_subject_count"].as_i64(),
            a["user_subject_count"].as_i64(),
            a["service_account_subject_count"].as_i64(),
            a["unresolved_refs"].as_i64()
        ),
        (Some(3), Some(1), Some(0), Some(2), Some(0))
    );
    assert_eq!(
        out.rel(
            "k8s.RoleBinding.binds_role",
            "k8s:a/RoleBinding/to-cluster-role"
        ),
        ["k8s:_cluster/ClusterRole/agg"]
    );
}

#[test]
fn hpa_and_pdb_resolve_their_targets() {
    let out = run_one(
        "hpa-pdb",
        "apiVersion: autoscaling/v2\nkind: HorizontalPodAutoscaler\nmetadata: {name: h}\nspec:\n  scaleTargetRef: {apiVersion: apps/v1, kind: StatefulSet, name: db}\n  maxReplicas: 5\n---\napiVersion: autoscaling/v1\nkind: HorizontalPodAutoscaler\nmetadata: {name: lost}\nspec:\n  scaleTargetRef: {kind: Deployment, name: nope}\n  minReplicas: 1\n  maxReplicas: 3\n---\napiVersion: policy/v1\nkind: PodDisruptionBudget\nmetadata: {name: p}\nspec:\n  maxUnavailable: 1\n  selector: {matchLabels: {app: db}}\n---\napiVersion: policy/v1\nkind: PodDisruptionBudget\nmetadata: {name: noselector}\nspec: {minAvailable: 2}\n---\napiVersion: apps/v1\nkind: StatefulSet\nmetadata: {name: db}\nspec:\n  template:\n    metadata: {labels: {app: db}}\n    spec: {containers: [{name: c, image: i:1}]}\n",
    );
    out.ok();
    assert_eq!(
        out.rel(
            "k8s.HorizontalPodAutoscaler.scales",
            "k8s:default/HorizontalPodAutoscaler/h"
        ),
        ["k8s:default/StatefulSet/db"]
    );
    let h = out.attrs("k8s:default/HorizontalPodAutoscaler/h");
    assert!(h.get("min_replicas").is_none());
    assert_eq!(
        (h["max_replicas"].as_i64(), h["unresolved_refs"].as_i64()),
        (Some(5), Some(0))
    );
    let l = out.attrs("k8s:default/HorizontalPodAutoscaler/lost");
    assert_eq!(
        (l["unresolved_refs"].as_i64(), l["min_replicas"].as_i64()),
        (Some(1), Some(1))
    );
    assert_eq!(out.relations_named("k8s.HorizontalPodAutoscaler.scales"), 1);
    assert_eq!(
        out.rel(
            "k8s.PodDisruptionBudget.protects",
            "k8s:default/PodDisruptionBudget/p"
        ),
        ["k8s:default/StatefulSet/db"]
    );
    assert_eq!(
        out.attrs("k8s:default/PodDisruptionBudget/p")["max_unavailable"],
        "1"
    );
    let n = out.attrs("k8s:default/PodDisruptionBudget/noselector");
    assert_eq!(
        (n["has_selector"].as_bool(), n["min_available"].as_str()),
        (Some(false), Some("2"))
    );
    assert_eq!(out.relations_named("k8s.PodDisruptionBudget.protects"), 1);
}

#[test]
fn labels_are_entities_with_stable_ids() {
    let out = run_one(
        "labels",
        "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: prod\n  labels:\n    pod-security.kubernetes.io/enforce: restricted\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d, labels: {team: pay}}\nspec:\n  template:\n    metadata: {labels: {app: d}}\n    spec: {containers: [{name: c, image: i:1}]}\n",
    );
    out.ok();
    let l = "k8s:_cluster/Namespace/prod#label/pod-security.kubernetes.io/enforce";
    assert_eq!(out.entity(l)["type"], "k8s.Label");
    assert_eq!(out.attrs(l)["value"], "restricted");
    assert_eq!(
        out.rel("k8s.Namespace.has_label", "k8s:_cluster/Namespace/prod"),
        [l]
    );
    assert_eq!(
        out.attrs("k8s:default/Deployment/d#label/team")["on_pod_template"],
        false
    );
    assert_eq!(
        out.attrs("k8s:default/Deployment/d#pod-label/app")["on_pod_template"],
        true
    );
    assert_eq!(
        out.rel("k8s.Workload.has_label", "k8s:default/Deployment/d")
            .len(),
        2
    );
}

#[test]
fn ids_namespaces_and_scope() {
    let out = run_files(
        "ids",
        &[(
            "m.yaml",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a}\n---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: b, namespace: kube-system}\n---\napiVersion: v1\nkind: Namespace\nmetadata: {name: n}\n---\napiVersion: storage.k8s.io/v1\nkind: StorageClass\nmetadata: {name: sc, namespace: ignored}\n---\napiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRole\nmetadata: {name: 'system:aggregate-to-view'}\nrules: []\n---\napiVersion: example.com/v1\nkind: Widget\nmetadata: {name: w}\n---\napiVersion: example.com/v1\nkind: Gadget\nmetadata: {name: g}\n---\napiVersion: apiextensions.k8s.io/v1\nkind: CustomResourceDefinition\nmetadata: {name: gadgets.example.com}\nspec: {group: example.com, scope: Cluster, names: {kind: Gadget}}\n---\napiVersion: v1\nkind: Node\nmetadata: {name: node1}\n",
        )],
        json!({"default_namespace": "team-a", "cluster_scoped_kinds": ["Widget"]}),
    );
    out.ok();
    for id in [
        "k8s:team-a/ConfigMap/a",
        "k8s:kube-system/ConfigMap/b",
        "k8s:_cluster/Namespace/n",
        "k8s:_cluster/StorageClass/sc",
        "k8s:_cluster/ClusterRole/system:aggregate-to-view",
        "k8s:_cluster/Widget/w",
        "k8s:_cluster/Gadget/g",
        "k8s:_cluster/CustomResourceDefinition/gadgets.example.com",
        "k8s:_cluster/Node/node1",
    ] {
        assert!(out.has_entity(id), "{id} in {:?}", out.entity_ids());
    }
    let sc = out.attrs("k8s:_cluster/StorageClass/sc");
    assert_eq!(sc["cluster_scoped"], true);
    assert!(sc.get("namespace").is_none());
    assert_eq!(out.entity("k8s:_cluster/Widget/w")["type"], "k8s.Object");
}

#[test]
fn a_crd_declaring_namespaced_scope_beats_the_builtin_cluster_list() {
    let out = run_one(
        "crd-ns",
        "apiVersion: apiextensions.k8s.io/v1\nkind: CustomResourceDefinition\nmetadata: {name: nodes.example.com}\nspec: {group: example.com, scope: Namespaced, names: {kind: Node}}\n---\napiVersion: example.com/v1\nkind: Node\nmetadata: {name: n}\n---\napiVersion: v1\nkind: Node\nmetadata: {name: core-node}\n",
    );
    out.ok();
    assert!(out.has_entity("k8s:default/Node/n"));
    assert!(out.has_entity("k8s:_cluster/Node/core-node"));
}

#[test]
fn cluster_scoped_crd_does_not_clobber_builtin_kinds_in_other_groups() {
    let out = run_one(
        "crd-group-isolation",
        "apiVersion: apiextensions.k8s.io/v1\nkind: CustomResourceDefinition\nmetadata: {name: services.example.com}\nspec: {group: example.com, scope: Cluster, names: {kind: Service}}\n---\napiVersion: apiextensions.k8s.io/v1\nkind: CustomResourceDefinition\nmetadata: {name: ingresses.example.com}\nspec: {group: example.com, scope: Cluster, names: {kind: Ingress}}\n---\napiVersion: apiextensions.k8s.io/v1\nkind: CustomResourceDefinition\nmetadata: {name: secrets.example.com}\nspec: {group: example.com, scope: Cluster, names: {kind: Secret}}\n---\napiVersion: apiextensions.k8s.io/v1\nkind: CustomResourceDefinition\nmetadata: {name: nogroup.example.com}\nspec: {scope: Cluster, names: {kind: ConfigMap}}\n---\napiVersion: apiextensions.k8s.io/v1\nkind: CustomResourceDefinition\nmetadata: {name: emptygroup.example.com}\nspec: {group: '', scope: Cluster, names: {kind: Pod}}\n---\napiVersion: v1\nkind: Service\nmetadata: {name: core-svc, namespace: ns}\nspec: {selector: {app: x}}\n---\napiVersion: networking.k8s.io/v1\nkind: Ingress\nmetadata: {name: core-ing, namespace: ns}\nspec: {rules: []}\n---\napiVersion: v1\nkind: Secret\nmetadata: {name: core-sec, namespace: ns}\n---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: core-cm, namespace: ns}\n---\napiVersion: v1\nkind: Pod\nmetadata: {name: core-pod, namespace: ns}\nspec: {containers: [{name: c, image: i:1}]}\n---\napiVersion: example.com/v1\nkind: Service\nmetadata: {name: cr-svc}\n---\napiVersion: example.com/v1\nkind: Ingress\nmetadata: {name: cr-ing}\n---\napiVersion: example.com/v1\nkind: Secret\nmetadata: {name: cr-sec}\n",
    );
    out.ok();
    assert_eq!(out.entity("k8s:ns/Service/core-svc")["type"], "k8s.Service");
    assert_eq!(out.entity("k8s:ns/Ingress/core-ing")["type"], "k8s.Ingress");
    assert_eq!(out.entity("k8s:ns/Secret/core-sec")["type"], "k8s.Secret");
    assert_eq!(
        out.entity("k8s:ns/ConfigMap/core-cm")["type"],
        "k8s.ConfigMap"
    );
    assert_eq!(out.entity("k8s:ns/Pod/core-pod")["type"], "k8s.Workload");
    assert_eq!(
        out.entity("k8s:_cluster/Service/cr-svc")["type"],
        "k8s.Object"
    );
    assert_eq!(
        out.entity("k8s:_cluster/Ingress/cr-ing")["type"],
        "k8s.Object"
    );
    assert_eq!(
        out.entity("k8s:_cluster/Secret/cr-sec")["type"],
        "k8s.Object"
    );
}

#[test]
fn statefulset_in_extensions_group_is_not_a_builtin_workload() {
    let out = run_one(
        "sts-extensions",
        "apiVersion: extensions/v1beta1\nkind: StatefulSet\nmetadata: {name: old-sts}\n---\napiVersion: extensions/v1beta1\nkind: Deployment\nmetadata: {name: old-dep}\nspec:\n  template:\n    spec: {containers: [{name: c, image: i:1}]}\n---\napiVersion: apps/v1\nkind: StatefulSet\nmetadata: {name: sts}\nspec:\n  template:\n    spec: {containers: [{name: c, image: i:1}]}\n",
    );
    out.ok();
    assert_eq!(
        out.entity("k8s:default/StatefulSet/old-sts")["type"],
        "k8s.Object"
    );
    assert_eq!(
        out.entity("k8s:default/Deployment/old-dep")["type"],
        "k8s.Workload"
    );
    assert_eq!(
        out.entity("k8s:default/StatefulSet/sts")["type"],
        "k8s.Workload"
    );
}

#[test]
fn same_kind_in_another_api_group_is_a_generic_object() {
    let out = run_one(
        "knative",
        "apiVersion: serving.knative.dev/v1\nkind: Service\nmetadata: {name: hello}\nspec: {template: {spec: {containers: [{image: x}]}}}\n---\napiVersion: v1\nkind: Service\nmetadata: {name: core}\nspec: {selector: {a: b}}\n",
    );
    out.ok();
    assert_eq!(
        out.entity("k8s:default/Service/hello")["type"],
        "k8s.Object"
    );
    assert_eq!(
        out.entity("k8s:default/Service/core")["type"],
        "k8s.Service"
    );
}

#[test]
fn list_kinds_expand_into_their_items() {
    let out = run_one(
        "list",
        "apiVersion: v1\nkind: List\nitems:\n  - apiVersion: v1\n    kind: ConfigMap\n    metadata: {name: a}\n  - apiVersion: v1\n    kind: List\n    items:\n      - {apiVersion: v1, kind: ConfigMap, metadata: {name: nested}}\n---\napiVersion: apps/v1\nkind: DeploymentList\nitems:\n  - apiVersion: apps/v1\n    kind: Deployment\n    metadata: {name: d}\n    spec:\n      template:\n        spec: {containers: [{name: c, image: i:1}]}\n---\napiVersion: v1\nkind: List\nitems: []\n",
    );
    out.ok();
    for id in [
        "k8s:default/ConfigMap/a",
        "k8s:default/ConfigMap/nested",
        "k8s:default/Deployment/d",
    ] {
        assert!(out.has_entity(id), "{id}");
    }
    assert_eq!(out.attrs("k8s:_inventory/.")["objects"], 3);
    assert_eq!(out.attrs("k8s:_inventory/.")["documents"], 3);
}

#[test]
fn documents_that_are_not_kubernetes_objects_are_skipped_and_counted() {
    let out = run_files(
        "skips",
        &[
            (
                "a.yaml",
                "# only a comment\n---\n---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: ok}\n---\n- a\n- b\n---\nstages: [build]\n---\napiVersion: v2\nname: chart\n---\nkind: Thing\nname: x\n",
            ),
            ("kustomization.yaml", "resources: [a.yaml]\n"),
            (
                "k/kustomization.yml",
                "apiVersion: kustomize.config.k8s.io/v1beta1\nkind: Kustomization\nresources: [../a.yaml]\n",
            ),
            ("k/old.yaml", "kind: Kustomization\nresources: []\n"),
            ("empty.yaml", ""),
        ],
        json!({}),
    );
    out.ok();
    let inv = out.attrs("k8s:_inventory/.");
    assert_eq!(inv["files"], 5);
    assert_eq!(inv["objects"], 1);
    assert_eq!(
        inv["skipped_empty"], 1,
        "`---` directly followed by `---`; empty.yaml has no document at all"
    );
    assert_eq!(
        inv["skipped_non_k8s"], 3,
        "a sequence, a plain mapping and kustomization.yaml"
    );
    assert_eq!(
        inv["skipped_incomplete"], 2,
        "apiVersion without kind, kind without apiVersion"
    );
    assert_eq!(inv["skipped_kustomize"], 2);
    assert_eq!(
        out.entity_ids()
            .iter()
            .filter(|i| i.starts_with("k8s:default/"))
            .count(),
        1
    );
}

#[test]
fn exclude_option_keeps_files_unread() {
    let out = run_files(
        "exclude",
        &[
            (
                "app/ok.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: ok}\n",
            ),
            (
                "chart/templates/d.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: {{ .Release.Name }}\n",
            ),
            (
                "overlays/prod/ok.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: ok}\n",
            ),
        ],
        json!({"exclude": ["chart/**", "overlays/**/*.yaml"]}),
    );
    out.ok();
    let inv = out.attrs("k8s:_inventory/.");
    assert_eq!(
        (
            inv["files"].as_i64(),
            inv["excluded_files"].as_i64(),
            inv["objects"].as_i64()
        ),
        (Some(1), Some(2), Some(1))
    );
    assert_eq!(
        out.entity("k8s:_inventory/.")["source_file"],
        "app/ok.yaml",
        "excluded files must not become the inventory source_file"
    );

    // Excluded file sorted before the first included file.
    let out = run_files(
        "exclude-first-file",
        &[
            (
                "00-excluded.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: ignored}\n",
            ),
            (
                "99-included.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: kept}\n",
            ),
        ],
        json!({"exclude": ["00-*.yaml"]}),
    );
    out.ok();
    assert_eq!(
        out.entity("k8s:_inventory/.")["source_file"],
        "99-included.yaml"
    );

    // When every file is excluded, no inventory entity cites an excluded file.
    let out = run_files(
        "exclude-all",
        &[(
            "00-excluded.yaml",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: ignored}\n",
        )],
        json!({"exclude": ["*.yaml"]}),
    );
    out.ok();
    assert!(!out.has_entity("k8s:_inventory/."));
}

#[test]
fn every_target_is_independent_and_gets_its_own_inventory() {
    let p = project("targets");
    p.write(
        "a/s.yaml",
        "apiVersion: v1\nkind: Service\nmetadata: {name: s}\nspec: {selector: {app: x}}\n",
    );
    p.write("b/d.yaml", "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d}\nspec:\n  template:\n    metadata: {labels: {app: x}}\n    spec: {containers: [{name: c, image: i:1}]}\n");
    let out = run_payload(&p.payload(
        vec![p.target("a", &["a/s.yaml"]), p.target("b", &["b/d.yaml"])],
        json!({}),
    ));
    out.ok();
    assert_eq!(
        out.relations_named("k8s.Service.selects"),
        0,
        "selectors never reach into another target"
    );
    assert_eq!(out.attrs("k8s:_inventory/a")["objects"], 1);
    assert_eq!(out.entity("k8s:_inventory/b")["source_file"], "b/d.yaml");
}

#[test]
fn relations_are_attributed_to_the_file_of_their_source() {
    let out = run_files(
        "attribution",
        &[
            (
                "svc.yaml",
                "apiVersion: v1\nkind: Service\nmetadata: {name: s}\nspec: {selector: {app: x}}\n",
            ),
            (
                "dep.yaml",
                "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d}\nspec:\n  template:\n    metadata: {labels: {app: x}}\n    spec: {containers: [{name: c, image: i:1}]}\n",
            ),
        ],
        json!({}),
    );
    out.ok();
    let rel = out
        .facts
        .iter()
        .find(|f| f["name"] == "k8s.Service.selects")
        .unwrap();
    assert_eq!(rel["source_file"], "svc.yaml");
    assert_eq!(rel["line"], 4, "the line of the selector");
    assert_eq!(
        out.entity("k8s:default/Deployment/d")["source_file"],
        "dep.yaml"
    );
}
