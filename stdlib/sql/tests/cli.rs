//! Runs the real binary the way the host does: payload v1 on stdin, Fact IR on stdout.

use serde_json::{Value, json};
use siv_ir::fact::FactRecord;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Project(PathBuf);

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "siv-extract-sql-it-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        for (name, text) in files {
            let p = dir.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        Project(dir.canonicalize().unwrap())
    }

    fn payload(&self, options: Value, scope: &str, files: &[&str]) -> Value {
        let abs: Vec<String> = files
            .iter()
            .map(|f| self.0.join(f).to_string_lossy().into_owned())
            .collect();
        json!({
            "project_root": self.0.to_string_lossy(),
            "cache_scope": "per_target",
            "options": options,
            "targets": [{
                "scope_key": scope,
                "path": self.0.join(scope).to_string_lossy(),
                "files": abs,
            }],
        })
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_raw(stdin: &str) -> Run {
    let mut child = Command::new(env!("CARGO_BIN_EXE_siv-extract-sql"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    Run {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

fn run(payload: &Value) -> Run {
    run_raw(&payload.to_string())
}

fn assert_fails(r: &Run, needle: &str) {
    assert_eq!(r.code, 1, "stderr: {}", r.stderr);
    assert_eq!(r.stdout, "", "a failed run must not print partial facts");
    assert!(r.stderr.contains(needle), "stderr: {}", r.stderr);
    assert_eq!(r.stderr.lines().count(), 1, "one error line: {}", r.stderr);
}

const MIGRATION: &str = "CREATE TABLE users (id int PRIMARY KEY, org_id int);
CREATE INDEX users_org_idx ON users (org_id);
ALTER TABLE users ENABLE ROW LEVEL SECURITY;
CREATE POLICY p ON users USING (org_id = 1);
";

#[test]
fn emits_valid_fact_ir_for_a_migration_directory() {
    let p = Project::new(&[
        ("db/001_init.sql", MIGRATION),
        (
            "db/002_more.sql",
            "ALTER TABLE users ADD COLUMN email text;",
        ),
    ]);
    let r = run(&p.payload(json!({}), "db", &["db/001_init.sql", "db/002_more.sql"]));
    assert_eq!((r.code, r.stderr.as_str()), (0, ""));
    let records: Vec<FactRecord> = r
        .stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
        .collect();
    assert!(matches!(records[0], FactRecord::Header { .. }));
    let entity_ids: Vec<&str> = records
        .iter()
        .filter_map(|r| match r {
            FactRecord::Entity { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    for id in [
        "sql:public.users",
        "sql:public.users.id",
        "sql:public.users.email",
        "sql:public.users#idx:users_org_idx",
        "sql:public.users#idx:users_pkey",
        "sql:public.users#policy:p",
    ] {
        assert!(entity_ids.contains(&id), "{id} missing from {entity_ids:?}");
    }
    // source_file is project-relative with `/`, and email comes from the second file
    for rec in &records {
        if let FactRecord::Entity {
            id,
            source_file,
            line,
            ..
        } = rec
            && id == "sql:public.users.email"
        {
            assert_eq!((source_file.as_str(), *line), ("db/002_more.sql", 1));
        }
    }
}

#[test]
fn output_is_deterministic() {
    let p = Project::new(&[("m/001.sql", MIGRATION)]);
    let payload = p.payload(json!({}), "m", &["m/001.sql"]);
    let (a, b) = (run(&payload), run(&payload));
    assert_eq!(a.code, 0);
    assert_eq!(a.stdout, b.stdout);
}

#[test]
fn replays_files_in_the_listed_order() {
    let p = Project::new(&[
        ("a.sql", "CREATE TABLE t (a int);"),
        ("b.sql", "ALTER TABLE t ADD COLUMN b int;"),
    ]);
    assert_eq!(run(&p.payload(json!({}), ".", &["a.sql", "b.sql"])).code, 0);
    // the reverse order references a table that does not exist yet
    assert_fails(
        &run(&p.payload(json!({}), ".", &["b.sql", "a.sql"])),
        "error: b.sql:1: table t does not exist",
    );
}

#[test]
fn natural_file_order_option_fixes_numeric_prefixes() {
    let p = Project::new(&[
        ("V2__b.sql", "ALTER TABLE t ADD COLUMN b int;"),
        ("V10__c.sql", "ALTER TABLE t RENAME COLUMN b TO c;"),
        ("V1__a.sql", "CREATE TABLE t (a int);"),
    ]);
    // the host lists files byte-wise: V1, V10, V2
    let listed = ["V1__a.sql", "V10__c.sql", "V2__b.sql"];
    assert_fails(
        &run(&p.payload(json!({}), ".", &listed)),
        "error: V10__c.sql:1: column b does not exist in table public.t",
    );
    let r = run(&p.payload(json!({"file_order": "natural"}), ".", &listed));
    assert_eq!(r.code, 0, "{}", r.stderr);
}

#[test]
fn parse_error_names_file_and_line_and_prints_nothing() {
    let p = Project::new(&[
        ("001.sql", "CREATE TABLE a (x int);"),
        (
            "002.sql",
            "CREATE TABLE b (x int);\n\nCREATE TABLE c (x int,, y int);\n",
        ),
    ]);
    assert_fails(
        &run(&p.payload(json!({}), ".", &["001.sql", "002.sql"])),
        "error: 002.sql:3: cannot parse SQL",
    );
}

#[test]
fn unknown_table_is_an_error_with_location() {
    let p = Project::new(&[
        ("001.sql", "CREATE TABLE a (x int);"),
        ("002.sql", "\n\nALTER TABLE ghost ADD COLUMN y int;"),
    ]);
    assert_fails(
        &run(&p.payload(json!({}), ".", &["001.sql", "002.sql"])),
        "error: 002.sql:3: table ghost does not exist",
    );
}

#[test]
fn unmodelled_schema_change_is_an_error_not_a_skip() {
    let p = Project::new(&[(
        "001.sql",
        "CREATE TABLE a (x int);\nCREATE TABLE b (LIKE a);",
    )]);
    assert_fails(
        &run(&p.payload(json!({}), ".", &["001.sql"])),
        "error: 001.sql:2: CREATE TABLE b ... LIKE is not modelled",
    );
}

#[test]
fn dialect_option_selects_the_parser() {
    let sql = "CREATE TABLE `Users` (id INT PRIMARY KEY AUTO_INCREMENT, KEY ix (id));";
    let p = Project::new(&[("m.sql", sql)]);
    // MySQL syntax is not Postgres syntax
    assert_fails(
        &run(&p.payload(json!({}), ".", &["m.sql"])),
        "error: m.sql:1: cannot parse SQL",
    );
    let r = run(&p.payload(json!({"dialect": "mysql"}), ".", &["m.sql"]));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout.contains(r#""id":"sql:default.Users""#),
        "{}",
        r.stdout
    );
}

#[test]
fn unknown_dialect_or_option_is_a_payload_error() {
    let p = Project::new(&[("m.sql", "CREATE TABLE t (a int);")]);
    assert_fails(
        &run(&p.payload(json!({"dialect": "oracle"}), ".", &["m.sql"])),
        "options.dialect \"oracle\" is unknown (expected one of postgres, mysql, sqlite, generic)",
    );
    assert_fails(
        &run(&p.payload(json!({"dialekt": "mysql"}), ".", &["m.sql"])),
        "options.dialekt is not an option",
    );
}

#[test]
fn payload_errors_fail_closed() {
    assert_fails(&run_raw(""), "stdin is empty");
    assert_fails(&run_raw("{"), "not valid JSON");
    let mut p =
        Project::new(&[("m.sql", "CREATE TABLE t (a int);")]).payload(json!({}), ".", &["m.sql"]);
    p["cache_scope"] = json!("per_file");
    assert_fails(&run(&p), "needs cache_scope = \"per_target\"");
}

#[test]
fn unreadable_file_is_an_error() {
    let p = Project::new(&[("m.sql", "CREATE TABLE t (a int);")]);
    assert_fails(
        &run(&p.payload(json!({}), ".", &["missing.sql"])),
        "error: missing.sql: cannot read file",
    );
}

#[test]
fn the_same_table_in_two_targets_is_an_error() {
    let p = Project::new(&[
        ("a/001.sql", "CREATE TABLE users (id int);"),
        ("b/001.sql", "CREATE TABLE users (id int);"),
    ]);
    let mut payload = p.payload(json!({}), "a", &["a/001.sql"]);
    let second = p.payload(json!({}), "b", &["b/001.sql"]);
    payload["targets"]
        .as_array_mut()
        .unwrap()
        .push(second["targets"][0].clone());
    assert_fails(
        &run(&payload),
        "table sql:public.users is defined by two targets",
    );
}

#[test]
fn input_outside_the_project_root_is_rejected() {
    let p = Project::new(&[("m.sql", "CREATE TABLE t (a int);")]);
    let mut payload = p.payload(json!({}), ".", &["m.sql"]);
    payload["targets"][0]["files"] = json!(["/etc/hostname"]);
    let r = run(&payload);
    assert_eq!(r.code, 1);
    assert_eq!(r.stdout, "");
    assert!(r.stderr.contains("outside project_root"), "{}", r.stderr);
}

#[test]
fn exclude_option_skips_matching_files() {
    let p = Project::new(&[
        (
            "db/V1__init.sql",
            "CREATE TABLE users (id int PRIMARY KEY);",
        ),
        ("db/U1__init.sql", "DROP TABLE users;"),
        ("db/seed/dev.sql", "CREATE TABLE dev_only (id int);"),
    ]);
    let r = run(&p.payload(
        json!({"file_order": "natural", "exclude": ["U*.sql", "db/seed/**"]}),
        "db",
        &["db/U1__init.sql", "db/V1__init.sql", "db/seed/dev.sql"],
    ));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout.contains(r#""id":"sql:public.users""#),
        "{}",
        r.stdout
    );
    assert!(!r.stdout.contains("dev_only"), "{}", r.stdout);
}
