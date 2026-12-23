//! The compiled `siv-extract-k8s` binary, as the host runs it: payload v1 on stdin, Fact IR on
//! stdout, one `error:` line on stderr and exit 1 on failure.

mod common;
use common::*;
use serde_json::json;

#[test]
fn binary_emits_header_then_sorted_facts_and_is_deterministic() {
    let p = project("binary-ok");
    p.write(
        "b.yaml",
        "apiVersion: v1\nkind: Service\nmetadata: {name: s}\nspec: {selector: {app: x}}\n",
    );
    p.write("a.yaml", DEPLOY);
    let payload = p.payload(vec![p.target(".", &["b.yaml", "a.yaml"])], json!({}));
    let first = run_binary_payload(&payload);
    first.ok();
    assert_eq!(
        first.facts[0],
        json!({"kind": "header", "schema_version": 1})
    );
    // The in-process run and the binary agree byte for byte, and a rerun is identical.
    assert_eq!(first.stdout, run_payload(&payload).stdout);
    assert_eq!(first.stdout, run_binary_payload(&payload).stdout);
    // Reordering the files of the payload does not change the facts.
    let swapped = p.payload(vec![p.target(".", &["a.yaml", "b.yaml"])], json!({}));
    assert_eq!(first.stdout, run_binary_payload(&swapped).stdout);
    assert!(first.has_entity("k8s:shop/Deployment/web"));
    assert!(first.has_entity("k8s:default/Service/s"));
    assert!(first.facts.iter().all(|f| {
        f["kind"] == "header"
            || f["source_file"]
                .as_str()
                .is_some_and(|s| !s.starts_with('/'))
    }));
}

#[test]
fn binary_failure_writes_nothing_to_stdout() {
    let p = project("binary-fail");
    p.write("ok.yaml", DEPLOY);
    p.write(
        "bad.yaml",
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: a\n  name: b\n",
    );
    let out =
        run_binary_payload(&p.payload(vec![p.target(".", &["ok.yaml", "bad.yaml"])], json!({})));
    assert_eq!(out.code, 1);
    assert_eq!(out.stdout, "");
    assert_eq!(
        out.stderr,
        "error: bad.yaml:5: invalid YAML: duplicated key in mapping\n"
    );
}

#[test]
fn binary_reads_only_the_listed_files() {
    let p = project("binary-listed");
    p.write(
        "listed.yaml",
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: listed}\n",
    );
    p.write(
        "unlisted.yaml",
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: unlisted}\n",
    );
    p.write("broken.yaml", "{ not: yaml");
    let out = run_binary_payload(&p.payload(vec![p.target(".", &["listed.yaml"])], json!({})));
    out.ok();
    assert!(out.has_entity("k8s:default/ConfigMap/listed"));
    assert!(!out.has_entity("k8s:default/ConfigMap/unlisted"));
}

#[test]
fn binary_handles_an_empty_target() {
    let p = project("binary-empty");
    let out = run_binary_payload(&p.payload(vec![p.target("empty", &[])], json!({})));
    out.ok();
    assert_eq!(out.facts.len(), 1, "header only: nothing to count");
}
