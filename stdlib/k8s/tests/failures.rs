//! Fail-closed behaviour: every case exits 1, writes nothing to stdout and names the file (and
//! the line where there is one) in a single stderr line.

mod common;
use common::*;
use serde_json::json;

fn fails(name: &str, yaml: &str, needles: &[&str]) {
    let out = run_one(name, yaml);
    out.fails_with(needles);
}

#[test]
fn invalid_yaml_names_file_and_line() {
    fails(
        "bad-yaml",
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a\n",
        &["error: m.yaml:", "invalid YAML"],
    );
    fails(
        "bad-indent",
        "apiVersion: v1\nkind: ConfigMap\n  metadata: x\n",
        &["error: m.yaml:3", "invalid YAML"],
    );
}

#[test]
fn a_duplicate_mapping_key_is_an_error_not_last_wins() {
    fails(
        "dup-key",
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: a\n  name: b\n",
        &["error: m.yaml:5", "duplicated key"],
    );
}

#[test]
fn an_error_in_a_later_document_or_file_leaves_stdout_empty() {
    let out = run_files(
        "late-error",
        &[
            (
                "a.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: good}\n",
            ),
            (
                "b.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: good2}\n---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: x}\ndata: [unterminated\n",
            ),
        ],
        json!({}),
    );
    out.fails_with(&["error: b.yaml:"]);
}

#[test]
fn templated_manifests_fail_closed_with_a_hint() {
    // Unquoted action: YAML reads a mapping where a name should be.
    fails(
        "helm-unquoted",
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: {{ .Release.Name }}\n",
        &[
            "error: m.yaml:4",
            "not a scalar",
            "Helm/Go template",
            "exclude",
        ],
    );
    // A control line is not YAML at all.
    fails(
        "helm-control",
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: a\n{{- if .Values.x }}\ndata: {a: b}\n{{- end }}\n",
        &["error: m.yaml:", "Helm/Go template"],
    );
    // Quoted actions are valid YAML but are not values: caught where the extractor reads them.
    fails(
        "helm-quoted-name",
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: \"{{ .Release.Name }}-cfg\"\n",
        &["error: m.yaml:4", "metadata.name contains template syntax"],
    );
    fails(
        "helm-quoted-image",
        "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d}\nspec:\n  template:\n    spec:\n      containers:\n        - name: c\n          image: \"{{ .Values.image }}\"\n",
        &[
            "error: m.yaml:9",
            "container.image contains template syntax",
        ],
    );
    fails(
        "helm-label",
        "apiVersion: v1\nkind: Service\nmetadata: {name: s}\nspec:\n  selector: {app: \"{{ .Values.app }}\"}\n",
        &["error: m.yaml:5", "template syntax"],
    );
}

#[test]
fn templated_files_can_be_excluded_instead() {
    let out = run_files(
        "helm-excluded",
        &[
            (
                "templates/d.yaml",
                "metadata:\n  name: {{ .Release.Name }}\n",
            ),
            (
                "ok.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: ok}\n",
            ),
        ],
        json!({"exclude": ["templates/**"]}),
    );
    out.ok();
    assert!(out.has_entity("k8s:default/ConfigMap/ok"));
}

#[test]
fn template_syntax_inside_unread_values_is_not_an_error() {
    let out = run_one(
        "template-in-data",
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: alerts}\ndata:\n  rules.yaml: |\n    summary: \"{{ $labels.instance }} is down\"\n",
    );
    out.ok();
    assert_eq!(out.attrs("k8s:default/ConfigMap/alerts")["key_count"], 1);
}

#[test]
fn duplicate_ids_name_both_locations() {
    let out = run_files(
        "dup-id",
        &[
            (
                "a.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: c, namespace: n}\n",
            ),
            (
                "b.yaml",
                "# overlay copy\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: c, namespace: n}\ndata: {x: y}\n",
            ),
        ],
        json!({}),
    );
    out.fails_with(&[
        "error: b.yaml:2",
        "duplicate object k8s:n/ConfigMap/c",
        "a.yaml:1",
    ]);
    // The same object in one file twice.
    fails(
        "dup-id-same-file",
        "apiVersion: v1\nkind: Namespace\nmetadata: {name: n}\n---\napiVersion: v1\nkind: Namespace\nmetadata: {name: n}\n",
        &["error: m.yaml:5", "m.yaml:1"],
    );
    // The default namespace makes these two the same object.
    let out = run_files(
        "dup-id-default-ns",
        &[
            (
                "a.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: c}\n",
            ),
            (
                "b.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: c, namespace: default}\n",
            ),
        ],
        json!({}),
    );
    out.fails_with(&["duplicate object k8s:default/ConfigMap/c"]);
}

#[test]
fn the_same_id_in_two_targets_is_an_error() {
    let p = project("dup-cross-target");
    let cm = "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: c}\n";
    p.write("env/a/c.yaml", cm);
    p.write("env/b/c.yaml", cm);
    let out = run_payload(&p.payload(
        vec![
            p.target("env/a", &["env/a/c.yaml"]),
            p.target("env/b", &["env/b/c.yaml"]),
        ],
        json!({}),
    ));
    out.fails_with(&[
        "env/b/c.yaml:1",
        "also defined at env/a/c.yaml:1",
        "target 'env/a'",
    ]);
}

#[test]
fn half_objects_are_errors_not_partial_facts() {
    for (name, yaml, needles) in [
        (
            "no-name",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {labels: {a: b}}\n",
            vec!["error: m.yaml:3", "no metadata.name"],
        ),
        (
            "generate-name",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {generateName: x-}\n",
            vec!["generateName", "stable identity"],
        ),
        (
            "no-metadata",
            "apiVersion: v1\nkind: ConfigMap\n",
            vec!["error: m.yaml:1", "no metadata"],
        ),
        (
            "name-slash",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a/b}\n",
            vec!["contains '/'"],
        ),
        (
            "name-not-string",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: [a]}\n",
            vec!["metadata.name must be a string, got a sequence"],
        ),
        (
            "no-spec",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d}\n",
            vec!["Deployment has no spec"],
        ),
        (
            "no-template",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d}\nspec: {replicas: 1}\n",
            vec!["no pod template"],
        ),
        (
            "no-containers",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d}\nspec: {template: {spec: {}}}\n",
            vec!["has no containers"],
        ),
        (
            "no-image",
            "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\nspec: {containers: [{name: c}]}\n",
            vec!["container \"c\" has no image"],
        ),
        (
            "dup-container",
            "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\nspec: {containers: [{name: c, image: i}, {name: c, image: j}]}\n",
            vec!["used twice"],
        ),
        (
            "replicas-string",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: d}\nspec:\n  replicas: '3'\n  template: {spec: {containers: [{name: c, image: i}]}}\n",
            vec![
                "error: m.yaml:5",
                "spec.replicas must be an integer, got a string",
            ],
        ),
        (
            "privileged-string",
            "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\nspec: {containers: [{name: c, image: i, securityContext: {privileged: 'yes'}}]}\n",
            vec!["privileged must be a boolean"],
        ),
        (
            "label-int",
            "apiVersion: v1\nkind: Service\nmetadata: {name: s}\nspec: {selector: {app: 1}}\n",
            vec!["must be a string, got an integer"],
        ),
        (
            "kind-not-string",
            "apiVersion: v1\nkind: 5\nmetadata: {name: s}\n",
            vec!["kind must be a string"],
        ),
        (
            "list-items-scalar",
            "apiVersion: v1\nkind: List\nitems: [1]\n",
            vec!["item of a List is not a Kubernetes object"],
        ),
        (
            "list-item-no-kind",
            "apiVersion: v1\nkind: List\nitems:\n  - {metadata: {name: x}}\n",
            vec!["error: m.yaml:4", "neither apiVersion nor kind"],
        ),
        (
            "list-items-map",
            "apiVersion: v1\nkind: List\nitems: {a: b}\n",
            vec!["items must be a sequence"],
        ),
        (
            "netpol-no-selector",
            "apiVersion: networking.k8s.io/v1\nkind: NetworkPolicy\nmetadata: {name: n}\nspec: {policyTypes: [Ingress]}\n",
            vec!["no spec.podSelector"],
        ),
        (
            "hpa-no-max",
            "apiVersion: autoscaling/v2\nkind: HorizontalPodAutoscaler\nmetadata: {name: h}\nspec: {scaleTargetRef: {kind: Deployment, name: d}}\n",
            vec!["no spec.maxReplicas"],
        ),
        (
            "binding-no-roleref",
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\nmetadata: {name: b}\n",
            vec!["no roleRef"],
        ),
        (
            "clusterbinding-sa-no-ns",
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRoleBinding\nmetadata: {name: b}\nroleRef: {kind: ClusterRole, name: r}\nsubjects: [{kind: ServiceAccount, name: sa}]\n",
            vec!["needs a namespace"],
        ),
        (
            "subject-kind",
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\nmetadata: {name: b}\nroleRef: {kind: Role, name: r}\nsubjects: [{kind: Robot, name: x}]\n",
            vec!["is not one of User, Group, ServiceAccount"],
        ),
        (
            "custom-tag",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: !Ref x}\n",
            vec!["unsupported YAML tag"],
        ),
        (
            "root-sa-ns-slash",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a, namespace: x/y}\n",
            vec!["not a valid namespace"],
        ),
        (
            "ns-cluster-reserved",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a, namespace: _cluster}\n",
            vec!["metadata.namespace \"_cluster\" is not a valid namespace"],
        ),
        (
            "ns-underscore-prefix",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a, namespace: _internal}\n",
            vec!["metadata.namespace \"_internal\" is not a valid namespace"],
        ),
        (
            "ns-whitespace",
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a, namespace: 'a b'}\n",
            vec!["metadata.namespace \"a b\" is not a valid namespace"],
        ),
        (
            "rolebinding-sa-empty-ns",
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\nmetadata: {name: b}\nroleRef: {kind: Role, name: r}\nsubjects: [{kind: ServiceAccount, name: sa, namespace: ''}]\n",
            vec!["subjects[].namespace \"\" is not a valid namespace"],
        ),
        (
            "clusterbinding-sa-empty-ns",
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRoleBinding\nmetadata: {name: b}\nroleRef: {kind: ClusterRole, name: r}\nsubjects: [{kind: ServiceAccount, name: sa, namespace: ''}]\n",
            vec!["subjects[].namespace \"\" is not a valid namespace"],
        ),
        (
            "clusterbinding-sa-cluster-ns",
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRoleBinding\nmetadata: {name: b}\nroleRef: {kind: ClusterRole, name: r}\nsubjects: [{kind: ServiceAccount, name: sa, namespace: _cluster}]\n",
            vec!["subjects[].namespace \"_cluster\" is not a valid namespace"],
        ),
        (
            "volumes-non-map",
            "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\nspec: {volumes: [bad], containers: [{name: c, image: i:1}]}\n",
            vec!["volumes[] must be a mapping, got a string"],
        ),
        (
            "projected-sources-non-map",
            "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\nspec: {volumes: [{name: v, projected: {sources: [123]}}], containers: [{name: c, image: i:1}]}\n",
            vec!["volume.projected.sources[] must be a mapping, got an integer"],
        ),
        (
            "image-pull-secrets-non-map",
            "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\nspec: {imagePullSecrets: [my-secret], containers: [{name: c, image: i:1}]}\n",
            vec!["imagePullSecrets[] must be a mapping, got a string"],
        ),
        (
            "ports-non-map",
            "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\nspec: {containers: [{name: c, image: i:1, ports: [80]}]}\n",
            vec!["ports[] must be a mapping, got an integer"],
        ),
        (
            "env-non-map",
            "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\nspec: {containers: [{name: c, image: i:1, env: [[a]]}]}\n",
            vec!["env[] must be a mapping, got a sequence"],
        ),
        (
            "env-from-non-map",
            "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\nspec: {containers: [{name: c, image: i:1, envFrom: [cm]}]}\n",
            vec!["envFrom[] must be a mapping, got a string"],
        ),
        (
            "ingress-rules-non-map",
            "apiVersion: networking.k8s.io/v1\nkind: Ingress\nmetadata: {name: i}\nspec: {rules: [bad]}\n",
            vec!["rules[] must be a mapping, got a string"],
        ),
        (
            "ingress-paths-non-map",
            "apiVersion: networking.k8s.io/v1\nkind: Ingress\nmetadata: {name: i}\nspec: {rules: [{http: {paths: [bad]}}]}\n",
            vec!["rules[].http.paths[] must be a mapping, got a string"],
        ),
        (
            "role-rules-non-map",
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: Role\nmetadata: {name: r}\nrules: [bad]\n",
            vec!["rules[] must be a mapping, got a string"],
        ),
    ] {
        let out = run_one(&format!("half-{name}"), yaml);
        assert_eq!(out.code, 1, "{name}: {}", out.stdout);
        out.fails_with(&needles);
    }
}

#[test]
fn invalid_options_and_unreadable_input_fail_closed() {
    for (name, opts, needle) in [
        (
            "opt-unknown",
            json!({"default_namespce": "x"}),
            "unknown option `default_namespce`",
        ),
        (
            "opt-type",
            json!({"exclude": "a"}),
            "`exclude` must be an array",
        ),
        ("opt-glob", json!({"exclude": ["[a"]}), "not a valid glob"),
    ] {
        let out = run_files(
            name,
            &[(
                "m.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a}\n",
            )],
            opts,
        );
        out.fails_with(&["error: invalid option:", needle]);
    }
    let p = project("not-utf8");
    std::fs::write(p.root.join("bad.yaml"), b"apiVersion: v1\nname: \xff\xfe\n").unwrap();
    run_payload(&p.payload(vec![p.target(".", &["bad.yaml"])], json!({})))
        .fails_with(&["error: bad.yaml:", "not valid UTF-8"]);
    let p = project("missing");
    run_payload(&p.payload(vec![p.target(".", &["gone.yaml"])], json!({})))
        .fails_with(&["error: gone.yaml:", "cannot read file"]);
    run_payload("{").fails_with(&["invalid payload"]);
}

#[test]
fn non_directory_cache_scope_is_rejected() {
    let p = project("per-file-scope");
    p.write(
        "m.yaml",
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a}\n",
    );
    let payload = json!({
        "project_root": p.root.to_string_lossy(),
        "cache_scope": "per_file",
        "options": {},
        "targets": [p.target("m.yaml", &["m.yaml"])],
    })
    .to_string();
    run_payload(&payload).fails_with(&["cache_scope = \"per_target\""]);
}
